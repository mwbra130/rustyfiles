//! Our own Properties window, with the tabs of Windows' property sheet:
//! - General: name, type, the app it opens with (and "Change…"), location, size / size on disk /
//!   contents, times, attributes (read-only, hidden, and the advanced ones: archive, indexing,
//!   compression, encryption; for a folder optionally down its whole tree), "Unblock" for a
//!   downloaded file. A drive shows its file system and how full it is instead.
//! - Shortcut (.lnk): target, arguments, start in, comment, how it runs, run as administrator,
//!   its icon.
//! - Compatibility (programs and shortcuts to them): compatibility mode, reduced colour, 640×480,
//!   full-screen optimisations, run as administrator, restart registration, ICC, high-DPI
//!   override — per user, as Windows stores them.
//! - Security: who may do what (read from the file's ACL), and the owner.
//! - Details: the version resource of programs, media / document properties, the file facts.
//! - Digital signatures: the embedded Authenticode signatures and whether Windows trusts them.
//! - Sharing (folders): the network name it is shared as.
//! - Customize (folders): the folder's own icon.
//! - Hashes (files).
//!
//! Every disk access happens on background threads; the window never waits on a slow drive.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rf_ui::{Icon, IconName as L, tokens::{caption, icon, space, typography}};
use rf_ui::input::InputState;
use gpui::*;
use rf_core::{Entry, EntryKind, format};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::compat::Compat;
use rf_win::fileinfo::{ARCHIVE, COMPRESSED, Dates, ENCRYPTED, Info, NOT_INDEXED};

use crate::image_cache::ImageCache;
use crate::preview::group;
use crate::select_box::{Choice, select_box};
use crate::t;
use crate::theme::{self, Palette};

const READONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;

/// What a Properties window may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lock {
    /// Every edit may be applied.
    Open,
    /// The file belongs to every account on the shared desktop. The file itself stays locked. The Compatibility settings still save because Windows keeps them for this user alone (issue 2073).
    #[cfg(any(windows, test))]
    Shared,
    /// Nothing may be applied. The desktop preview uses this for files it must not change.
    #[cfg(any(windows, test))]
    ReadOnly,
}

impl Lock {
    /// Whether Apply may go ahead with these edits. A shared file lets only the Compatibility settings through.
    fn allows(self, compat_changed: bool, file_changed: bool) -> bool {
        #[cfg(not(any(windows, test)))]
        let _ = (compat_changed, file_changed);
        match self {
            Lock::Open => true,
            #[cfg(any(windows, test))]
            Lock::Shared => compat_changed && !file_changed,
            #[cfg(any(windows, test))]
            Lock::ReadOnly => false,
        }
    }
}

type OpenWindow = (Vec<String>, Lock, AnyWindowHandle, WeakEntity<PropsView>);

thread_local! {
    /// The Properties windows that are open: the items each one shows (see [`same_items`]), how it is locked, its window and what
    /// is in it.
    static OPEN: std::cell::RefCell<Vec<OpenWindow>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether the link to Windows' own property sheet is left out: inside an archive Windows has nothing to show, and Linux has no
/// such sheet (the link did nothing there).
fn no_windows_properties(in_archive: bool) -> bool {
    in_archive || cfg!(target_os = "linux")
}

/// The items of a Properties window as one value that is equal for the same items in any order and any letter case.
fn same_items(paths: &[PathBuf]) -> Vec<String> {
    let mut key: Vec<String> = paths.iter().map(|p| p.to_string_lossy().trim_end_matches('\\').to_lowercase()).collect();
    key.sort();
    key.dedup();
    key
}

/// The window that already shows exactly these items, if it is still open. Windows that were closed leave the list here.
fn open_window_for(key: &[String], locked: Lock, cx: &mut App) -> Option<(AnyWindowHandle, WeakEntity<PropsView>)> {
    let all: Vec<OpenWindow> = OPEN.with(|o| std::mem::take(&mut *o.borrow_mut()));
    let alive: Vec<_> = all.into_iter().filter(|(_, _, h, _)| h.update(cx, |_, _, _| ()).is_ok()).collect();
    let found = alive.iter().find(|(k, l, ..)| k.as_slice() == key && *l == locked).map(|(_, _, h, v)| (*h, v.clone()));
    OPEN.with(|o| *o.borrow_mut() = alive);
    found
}

/// Whether any Properties window is open (e.g. opened via `org.freedesktop.FileManager1.ShowItemProperties`
/// in a `--no-window` D-Bus-activated process, #5412).
#[cfg(target_os = "linux")]
pub(crate) fn window_open(cx: &App) -> bool {
    let open = cx.windows();
    OPEN.with(|o| o.borrow().iter().any(|(_, _, h, _)| open.iter().any(|w| w.window_id() == h.window_id())))
}

/// Opens a Properties window for `paths`, on the display of the window in front. One window per item (or per set of items): asked
/// again for what a window already shows, that window comes to the front instead of a second one opening over it (issue 337:
/// every click on Properties opened another window, and the earlier ones lay behind the main window).
pub fn open(paths: Vec<PathBuf>, images: Entity<ImageCache>, cx: &mut App) {
    open_with(paths, images, Lock::Open, cx);
}

/// Like [`open`], with the writes `locked` allows. Every edit is applied in one place. [`PropsView::apply`] refuses the rest.
pub fn open_with(paths: Vec<PathBuf>, images: Entity<ImageCache>, locked: Lock, cx: &mut App) {
    open_on(paths, images, locked, Page::General, cx)
}

/// [`open_with`] on page `start` (General, or the Hashes of one file).
fn open_on(paths: Vec<PathBuf>, images: Entity<ImageCache>, locked: Lock, start: Page, cx: &mut App) {
    open_on_display(paths, images, locked, start, true, cx)
}

/// `may_wait`: the window in front may be asked for its display later, once it is free (see below).
fn open_on_display(paths: Vec<PathBuf>, images: Entity<ImageCache>, locked: Lock, start: Page, may_wait: bool, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    // An item on an SFTP server: the window reads and writes through Windows' own file calls, which take its `sftp://` address for a
    // bad name (os error 123) and would offer attribute boxes and Apply for a file they cannot reach (issue 1379)
    if paths.iter().any(|p| rf_win::sftp::is_sftp(p)) {
        crate::status_center::start(cx, t!("Özellikler").to_string(), |_| {
            Err(anyhow::anyhow!(t!("Properties are not shown for items on an SFTP server yet.")))
        });
        return;
    }
    let key = same_items(&paths);
    if let Some((open, view)) = open_window_for(&key, locked, cx) {
        if open.update(cx, |_, window, _| window.activate_window()).is_ok() {
            let _ = view.update(cx, |v, cx| v.measure_again(cx));
            return;
        }
    }
    // The window in front names the display. Opened from that window's own click (the preview's "Calculate hash", its right-click
    // menu), the window is in the middle of being updated and cannot be asked: the display came back empty and the window opened on
    // the primary monitor, whichever monitor the app was on (Discord, 2026-12-01: "Properties opens on the primary monitor"). Then it
    // is asked once more right after, when that update is over.
    let display = match cx.active_window().map(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id()))) {
        Some(Ok(d)) => d,
        Some(Err(_)) if may_wait => {
            cx.defer(move |cx| open_on_display(paths, images, locked, start, false, cx));
            return;
        }
        _ => None,
    };
    // the size the user last left it at, or the default, never more than most of the display (it was 500 x 680 always, which filled a
    // laptop's screen at 150 %: "it would be nice if file properties opened up in a small window", a Discord report)
    let screen = display.and_then(|id| cx.find_display(id)).or_else(|| cx.primary_display()).map(|d| d.bounds().size);
    let wanted = cx.global::<crate::settings::Settings>().props_size.unwrap_or(DEFAULT_SIZE);
    let [w, h] = fit_size(wanted, screen.map(|s| [f32::from(s.width), f32::from(s.height)]));
    let options = gpui::WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(w), px(h)), cx))),
        display_id: display,
        window_min_size: Some(size(px(MIN_SIZE[0]), px(MIN_SIZE[1]))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(options, cx, move |window, cx| {
        // it often lies over a main window: with glass behind it, the glass must not bend its picture
        crate::glass::keep_out_of_capture(crate::look::window::hwnd_of(window));
        rf_win::menu_theme::follow(crate::look::window::hwnd_of(window));
        cx.new(|cx| {
            let mut v = PropsView::new(paths, images, window, cx);
            v.locked = locked;
            let eff = default_start_page(&v.paths, start);
            // (opened on a page of its own: Hashes, or Shortcut / WebShortcut when opening a .lnk / .url)
            if eff == Page::Hashes && v.paths.len() == 1 && v.paths[0].is_file() {
                let path = v.paths[0].clone();
                v.hash = Some(cx.new(|cx| crate::hash_panel::HashPanel::new(path, cx)));
                v.start_page = Some(Page::Hashes);
            } else if eff != Page::General {
                v.start_page = Some(eff);
            }
            v
        })
    }) {
        Ok((handle, view)) => OPEN.with(|o| o.borrow_mut().push((key, locked, handle, view.downgrade()))),
        Err(e) => log::error!("properties window: {e:#}"),
    }
}

/// Opens Properties for one file on its Hashes page: the preview pane's "Calculate hash" (Discord, 2026-12-01: the hashes squeezed
/// the preview; Files keeps them in Properties too). A Properties window of the file that is open already is brought forward.
pub fn open_hashes(path: PathBuf, images: Entity<ImageCache>, cx: &mut App) {
    open_on(vec![path], images, Lock::Open, Page::Hashes, cx);
}

/// A Properties window renamed its item: it is that item's window from now on.
fn items_changed(window: AnyWindowHandle, paths: &[PathBuf]) {
    OPEN.with(|o| {
        if let Some(entry) = o.borrow_mut().iter_mut().find(|(_, _, h, _)| *h == window) {
            entry.0 = same_items(paths);
        }
    });
}

/// The Properties window's size the first time (logical px).
pub const DEFAULT_SIZE: [f32; 2] = [520., 640.];
/// The window's least size (as `window_min_size`).
const MIN_SIZE: [f32; 2] = [460., 460.];

fn default_start_page(paths: &[PathBuf], start: Page) -> Page {
    if start != Page::General || paths.len() != 1 {
        return start;
    }
    match ext_of(&paths[0]).as_str() {
        "lnk" => Page::Shortcut,
        "url" | "website" => Page::WebShortcut,
        _ => Page::General,
    }
}

/// `wanted`, no smaller than [`MIN_SIZE`] and no larger than 90 % of the display (`screen`, when known).
fn fit_size(wanted: [f32; 2], screen: Option<[f32; 2]>) -> [f32; 2] {
    let mut out = [wanted[0].max(MIN_SIZE[0]), wanted[1].max(MIN_SIZE[1])];
    if let Some(s) = screen {
        for i in 0..2 {
            out[i] = out[i].min((s[i] * 0.9).max(MIN_SIZE[i]));
        }
    }
    out
}

#[cfg(test)]
mod size_tests {
    use super::{DEFAULT_SIZE, fit_size};

    #[test]
    fn a_window_is_found_again_by_its_items_in_any_order_and_letter_case() {
        use super::same_items;
        use std::path::PathBuf;
        let a = same_items(&[PathBuf::from(r"C:\Docs\a.txt"), PathBuf::from(r"C:\Docs\B.txt")]);
        let b = same_items(&[PathBuf::from(r"c:\docs\b.txt"), PathBuf::from(r"C:\Docs\a.txt")]);
        assert_eq!(a, b);
        assert_ne!(a, same_items(&[PathBuf::from(r"C:\Docs\a.txt")]));
        // a folder with and without its closing backslash is one item
        assert_eq!(same_items(&[PathBuf::from(r"C:\Docs\")]), same_items(&[PathBuf::from(r"C:\Docs")]));
    }

    #[test]
    fn the_window_keeps_the_size_it_was_left_at_within_the_display() {
        assert_eq!(fit_size(DEFAULT_SIZE, Some([1920., 1080.])), DEFAULT_SIZE);
        assert_eq!(fit_size([700., 900.], Some([1920., 1080.])), [700., 900.]);
        // a laptop at 150 %: 1366 x 768 physical is about 910 x 512 logical
        assert_eq!(fit_size([500., 680.], Some([910., 512.])), [500., 460.8]);
        // never under the least size
        assert_eq!(fit_size([100., 100.], None), [460., 460.]);
    }

    #[test]
    fn shortcuts_open_on_shortcut_tab_by_default() {
        use super::{Page, default_start_page};
        use std::path::PathBuf;
        assert_eq!(default_start_page(&[PathBuf::from(r"C:\App\a.lnk")], Page::General), Page::Shortcut);
        assert_eq!(default_start_page(&[PathBuf::from(r"C:\App\a.URL")], Page::General), Page::WebShortcut);
        assert_eq!(default_start_page(&[PathBuf::from(r"C:\App\a.txt")], Page::General), Page::General);
        assert_eq!(
            default_start_page(&[PathBuf::from(r"C:\App\a.lnk"), PathBuf::from(r"C:\App\b.lnk")], Page::General),
            Page::General
        );
        assert_eq!(default_start_page(&[PathBuf::from(r"C:\App\a.lnk")], Page::Hashes), Page::Hashes);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Page {
    General,
    Shortcut,
    WebShortcut,
    Compat,
    Security,
    Details,
    Signatures,
    Sharing,
    Customize,
    Hashes,
}

/// Unlike automatic measurements, Windows Properties counts the cloud items in a listing (issue 8798).
/// The second value says that some folders could not be listed.
fn folder_totals(path: &Path, attrs: u32, cancelled: &dyn Fn() -> bool) -> Option<(rf_win::foldersize::FolderSize, bool)> {
    #[cfg(windows)]
    {
        rf_win::foldersize::properties_size(path, attrs, cancelled)
    }
    #[cfg(not(windows))]
    {
        let _ = attrs;
        crate::preview::size_cache().get_or_compute(path, cancelled, &mut |_| {}).ok().map(|fs| (fs, false))
    }
}

/// Totals for a multi-selection.
#[derive(Default, Clone)]
struct Totals {
    files: u64,
    dirs: u64,
    bytes: u64,
    on_disk: u64,
    allocation_missing: bool,
    partial: bool,
    /// Selected folders (the selection itself, not what is inside).
    sel_dirs: u64,
    /// None before the first file; Some(Some(ext)) while every selected file has `ext`
    /// ("" = none); Some(None) once they differ.
    same_ext: Option<Option<String>>,
    /// When the selected items were created and modified, in the same way: `Some(None)` once they differ.
    dates: [Option<Option<i64>>; 2],
    done: bool,
}

/// How a date is typed: the same everywhere, as "01/02" is another day in another country.
const DATE_TYPED: &str = "%Y-%m-%d %H:%M:%S";

/// A file's date as it is typed. "" for one that is not kept.
fn date_text(ms: i64) -> String {
    if ms == 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.with_timezone(&chrono::Local).format(DATE_TYPED).to_string()).unwrap_or_default()
}

/// The date typed, in this PC's time zone; the seconds may be left out. `None` for what is no date, an hour the clocks jumped over and
/// a year Windows cannot keep.
fn date_typed(text: &str) -> Option<std::time::SystemTime> {
    use chrono::{Datelike as _, TimeZone as _};
    let text = text.trim();
    let at = [DATE_TYPED, "%Y-%m-%d %H:%M"].iter().find_map(|f| chrono::NaiveDateTime::parse_from_str(text, f).ok())?;
    if !(1602..=9999).contains(&at.year()) {
        return None;
    }
    let at = chrono::Local.from_local_datetime(&at).earliest()?.timestamp();
    let off = std::time::Duration::from_secs(at.unsigned_abs());
    if at < 0 { std::time::UNIX_EPOCH.checked_sub(off) } else { std::time::UNIX_EPOCH.checked_add(off) }
}

/// A checkbox over one attribute bit: None = mixed across the selection; `was` = on load.
#[derive(Clone, Copy, Default, PartialEq)]
struct Flag {
    now: Option<bool>,
    was: Option<bool>,
}

impl Flag {
    fn load(v: Option<bool>) -> Self {
        Flag { now: v, was: v }
    }
    fn changed(&self) -> bool {
        self.now != self.was
    }
    fn toggle(&mut self) {
        self.now = Some(!self.now.unwrap_or(false));
    }
    fn commit(&mut self) {
        self.was = self.now;
    }
}

/// The attribute checkboxes (indexed = NOT_CONTENT_INDEXED clear).
#[derive(Clone, Copy, Default, PartialEq)]
struct Attrs {
    readonly: Flag,
    hidden: Flag,
    archive: Flag,
    indexed: Flag,
    compressed: Flag,
    encrypted: Flag,
    system: Flag,
}

impl Attrs {
    fn all(&mut self) -> [&mut Flag; 7] {
        [&mut self.readonly, &mut self.hidden, &mut self.archive, &mut self.indexed, &mut self.compressed, &mut self.encrypted, &mut self.system]
    }
    fn changed(&self) -> bool {
        let mut c = *self;
        c.all().iter().any(|f| f.changed())
    }
    fn commit(&mut self) {
        for f in self.all() {
            f.commit();
        }
    }
}

/// Folds one item's attribute bits into the selection's tri-states.
fn merge_attrs(acc: &mut [Option<bool>; 7], attrs: u32, first: bool) {
    let bits = [
        attrs & READONLY != 0,
        attrs & HIDDEN != 0,
        attrs & ARCHIVE != 0,
        attrs & NOT_INDEXED == 0,
        attrs & COMPRESSED != 0,
        attrs & ENCRYPTED != 0,
        attrs & SYSTEM != 0,
    ];
    for (a, b) in acc.iter_mut().zip(bits) {
        *a = if first || *a == Some(b) { Some(b) } else { None };
    }
}

fn attrs_from(v: [Option<bool>; 7]) -> Attrs {
    Attrs {
        readonly: Flag::load(v[0]),
        hidden: Flag::load(v[1]),
        archive: Flag::load(v[2]),
        indexed: Flag::load(v[3]),
        compressed: Flag::load(v[4]),
        encrypted: Flag::load(v[5]),
        system: Flag::load(v[6]),
    }
}

/// What the Shortcut tab's "Run as administrator" box shows (issue 3880): Windows starts a shortcut elevated from the
/// shortcut's own flag (`SLDF_RUNAS_USER`, what Explorer's Advanced dialog sets) or from the target program's
/// compatibility setting (`RUNASADMIN`, the Compatibility tab's box). It is on when either of the two RustyFiles writes
/// asks for it, partly on (None) when only the all-users setting, which RustyFiles only reads, does.
fn admin_box(link: bool, compat: bool, all_users: bool) -> Option<bool> {
    if link || compat {
        Some(true)
    } else if all_users {
        None
    } else {
        Some(false)
    }
}

/// A click on that box returns the new (shortcut flag, the target program's per-user compatibility setting) (issue
/// 3880): turning it off clears both places that start the shortcut elevated; turning it on sets the shortcut's own
/// flag only, never the program's compatibility setting, which would reach every shortcut of that program (and the
/// admin helper refuses to turn it on through the pipe).
fn admin_click(link: bool, compat: bool) -> (bool, bool) {
    if link || compat { (false, false) } else { (true, false) }
}

/// What a single item's background load brings.
#[derive(Default)]
struct Loaded {
    info: Option<Result<Info, String>>,
    blocked: bool,
    /// Named data streams (NTFS alternate data streams): (name, bytes).
    streams: Vec<(String, u64)>,
    /// The volume can compress / encrypt.
    caps: (bool, bool),
    drive: Option<rf_win::drives::Drive>,
    share: Option<String>,
    pe: Option<rf_win::pe::PeInfo>,
    signatures: Option<rf_win::signature::Signatures>,
    link: Option<rf_win::shortcut::Details>,
    web_shortcut: Option<Result<rf_win::internet_shortcut::InternetShortcut, String>>,
    /// The program the Compatibility tab is about (the file, or the shortcut's target).
    compat_exe: Option<PathBuf>,
    compat: Compat,
    compat_all_users: Compat,
    folder_icon: Option<(String, i32)>,
    folder_tags: Vec<String>,
    /// Title, tags and the like, when the file's type lets them be written.
    desc: Option<rf_win::props::Editable>,
}

/// The shortcut tab's text fields.
struct LinkInputs {
    target: Entity<InputState>,
    args: Entity<InputState>,
    dir: Entity<InputState>,
    comment: Entity<InputState>,
}

#[derive(Clone, Copy)]
enum IconTarget {
    Folder,
    Link,
    WebLink,
}

pub struct PropsView {
    /// A pending write of the window's size (see `new`).
    size_save: Option<Task<()>>,
    paths: Vec<PathBuf>,
    images: Entity<ImageCache>,
    page: Page,
    info: Option<Result<Info, String>>,
    folder: Option<Option<(rf_win::foldersize::FolderSize, bool)>>,
    totals: Option<Totals>,
    media: Vec<(&'static str, String)>,
    name: Option<Entity<InputState>>,
    attrs: Attrs,
    /// The created and the modified date while they are typed, each with the text it began with.
    dates: [Option<(Entity<InputState>, String)>; 2],
    /// The dates this window has given the items: a total still being counted read the ones before.
    dates_set: Dates,
    /// The volume can compress / encrypt (Advanced attributes shows those only then).
    caps: (bool, bool),
    advanced_open: bool,
    /// A folder's attribute change goes down its whole tree too.
    recurse: bool,
    /// A single downloaded file (Windows may block it), and whether the user ticked "Unblock".
    blocked: bool,
    /// Named data streams (NTFS alternate data streams): (name, bytes).
    streams: Vec<(String, u64)>,
    unblock: bool,
    drive: Option<rf_win::drives::Drive>,
    share: Option<String>,
    pe: Option<rf_win::pe::PeInfo>,
    signatures: Option<rf_win::signature::Signatures>,
    sig_sel: usize,
    security: Option<Result<rf_win::security::Security, String>>,
    #[cfg(not(target_os = "linux"))]
    sec_sel: usize,
    /// Linux: the Security tab's executable checkbox, as shown now and as loaded (issue 4512).
    executable: Option<bool>,
    executable_loaded: Option<bool>,
    link: Option<rf_win::shortcut::Details>,
    link_loaded: Option<rf_win::shortcut::Details>,
    link_inputs: Option<LinkInputs>,
    web_shortcut: Option<Result<rf_win::internet_shortcut::InternetShortcut, String>>,
    url_input: Option<Entity<InputState>>,
    web_icon: Option<(String, i32)>,
    web_icon_loaded: Option<(String, i32)>,
    /// The Shortcut tab's "Shortcut key" field (see hotkey_field.rs).
    hotkey: crate::hotkey_field::HotkeyState,
    /// The Details tab's writable fields as loaded, and their text boxes (title, subject, tags,
    /// comment, authors).
    desc_loaded: Option<rf_win::props::Editable>,
    desc_inputs: Option<[Entity<InputState>; 5]>,
    /// A drive's label as loaded, and its text box.
    label_loaded: String,
    label_input: Option<Entity<InputState>>,
    compat_exe: Option<PathBuf>,
    compat: Compat,
    compat_loaded: Compat,
    compat_all_users: Compat,
    folder_icon: Option<(String, i32)>,
    folder_icon_loaded: Option<(String, i32)>,
    folder_tags_input: Option<Entity<InputState>>,
    folder_tags_loaded: String,
    hash: Option<Entity<crate::hash_panel::HashPanel>>,
    error: Option<SharedString>,
    busy: bool,
    /// How [`open_with`] locked this window. [`PropsView::apply`] writes only what it allows.
    locked: Lock,
    /// The page asked for at the opening (see `open_hashes`): shown as soon as the item is read and the page is there.
    start_page: Option<Page>,
    frame_dark: Option<bool>,
    /// Whether the window was made see-through (Linux Acrylic, `theme::properties_acrylic`), to change it when the setting changes.
    acrylic_seen: bool,
    /// The window's HyperGlass when the backdrop setting is Glass (it opens on Mica and turns see-through once the engine runs).
    glass: crate::glass_watch::WindowGlass,
    cancel: Arc<AtomicBool>,
    focus: FocusHandle,
}

impl Drop for PropsView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// Whether another item has the name `to` that `from` is to get. `from` itself, where only the case of letters changes, is not one:
/// the disk says so, as `Ö` and `ö` are one name to Windows, while `A` and `a` are two on most Linux disks.
fn name_taken(from: &Path, to: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    std::fs::symlink_metadata(to).is_ok() && real(to) != real(from)
}

/// Gives `from` the name `to` in the same folder; an item that has the name is never replaced.
fn rename_item(from: &Path, to: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let done = rf_win::fileops::rename_no_replace(from, to);
    // (its rename also changes only the case on a FAT disk, where the plain call finds the item itself in the way)
    #[cfg(not(windows))]
    let done = rf_win::fileops::rename(from, &file_name(to)).map(drop);
    done.map_err(|e| if name_taken(from, to) { t!("Bu adla bir öğe zaten var").to_string() } else { e.to_string() })
}

fn ext_of(p: &Path) -> String {
    p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Programs and other files that carry a version resource.
fn is_pe(p: &Path) -> bool {
    matches!(ext_of(p).as_str(), "exe" | "dll" | "sys" | "ocx" | "cpl" | "scr" | "drv" | "efi" | "mui" | "ax" | "com")
}

/// Files that can carry an embedded Authenticode signature.
fn signable(p: &Path) -> bool {
    is_pe(p) || matches!(ext_of(p).as_str(), "msi" | "msp" | "cab" | "cat" | "ps1" | "psm1" | "psd1" | "vbs" | "js" | "appx" | "msix" | "appxbundle" | "msixbundle")
}

/// A drive's root ("C:\").
fn is_root(p: &Path) -> bool {
    p.parent().is_none() && p.to_string_lossy().contains(':')
}

/// Text with a breaking point after each backslash (long paths wrap at folders).
fn breakable(s: &str) -> String {
    s.replace('\\', "\\\u{200B}")
}

/// What [`breakable`] made, without its breaking points: a row's copy button hands the clipboard what it shows, and a folder path
/// pasted into a terminal carried the zero width spaces, so `cd` found no such folder (issue 1879). Only a space right after a
/// backslash is taken out, so text that is not a path is copied as it reads.
fn unbreakable(s: &str) -> String {
    s.replace("\\\u{200B}", "\\")
}

impl PropsView {
    fn new(paths: Vec<PathBuf>, images: Entity<ImageCache>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        // the size the user gives the window is the next window's (written once the resize has settled)
        cx.observe_window_bounds(window, |this, window, cx| {
            if window.is_maximized() || window.is_fullscreen() {
                return;
            }
            let s = window.bounds().size;
            let now = [f32::from(s.width).round(), f32::from(s.height).round()];
            if cx.global::<crate::settings::Settings>().props_size == Some(now) {
                return;
            }
            this.size_save = Some(cx.spawn(async move |_, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                cx.update(|cx| crate::settings::update(cx, |s| s.props_size = Some(now)));
            }));
        })
        .detach();
        let single = paths.len() == 1 && !is_root(&paths[0]);
        let name = single.then(|| {
            let n = file_name(&paths[0]);
            cx.new(|cx| {
                let mut s = InputState::new(window, cx);
                s.set_value(n, window, cx);
                s
            })
        });
        let mut v = Self {
            size_save: None,
            paths,
            images,
            page: Page::General,
            info: None,
            folder: None,
            totals: None,
            media: Vec::new(),
            name,
            attrs: Attrs::default(),
            dates: [None, None],
            dates_set: Dates::default(),
            caps: (false, false),
            advanced_open: false,
            recurse: false,
            blocked: false,
            streams: Vec::new(),
            unblock: false,
            drive: None,
            share: None,
            pe: None,
            signatures: None,
            sig_sel: 0,
            security: None,
            #[cfg(not(target_os = "linux"))]
            sec_sel: 0,
            executable: None,
            executable_loaded: None,
            link: None,
            link_loaded: None,
            link_inputs: None,
            web_shortcut: None,
            url_input: None,
            web_icon: None,
            web_icon_loaded: None,
            hotkey: crate::hotkey_field::HotkeyState::new(window, cx),
            desc_loaded: None,
            desc_inputs: None,
            label_loaded: String::new(),
            label_input: None,
            compat_exe: None,
            compat: Compat::default(),
            compat_loaded: Compat::default(),
            compat_all_users: Compat::default(),
            folder_icon: None,
            folder_icon_loaded: None,
            folder_tags_input: None,
            folder_tags_loaded: String::new(),
            hash: None,
            error: None,
            busy: false,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            cancel: Default::default(),
            focus: cx.focus_handle(),
            locked: Lock::Open,
            start_page: None,
        };
        v.load(window, cx);
        window.focus(&v.focus, cx);
        window.activate_window();
        v
    }

    fn single(&self) -> Option<&Path> {
        (self.paths.len() == 1).then(|| self.paths[0].as_path())
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.single().map(Path::to_path_buf) {
            let p = path.clone();
            let task = cx.background_spawn(async move { rf_win::fileinfo::keeping_access_time(&p, || load_one(&p)) });
            cx.spawn_in(window, async move |this, cx| {
                let l = task.await;
                let _ = this.update_in(cx, |v, window, cx| {
                    v.blocked = l.blocked;
                    v.streams = l.streams;
                    v.caps = l.caps;
                    v.drive = l.drive;
                    v.share = l.share;
                    v.pe = l.pe;
                    v.signatures = l.signatures;
                    v.compat_exe = l.compat_exe;
                    v.compat = l.compat.clone();
                    v.compat_loaded = l.compat;
                    v.compat_all_users = l.compat_all_users;
                    v.folder_icon = l.folder_icon.clone();
                    v.folder_icon_loaded = l.folder_icon;
                    let mk_input = |s: &str, window: &mut Window, cx: &mut Context<Self>| {
                        let s = s.to_string();
                        cx.new(|cx| {
                            let mut i = InputState::new(window, cx);
                            i.set_value(s, window, cx);
                            i
                        })
                    };
                    if l.info.as_ref().is_some_and(|r| r.as_ref().is_ok_and(|i| i.is_dir)) && v.drive.is_none() {
                        let joined = l.folder_tags.join("; ");
                        v.folder_tags_loaded = joined.clone();
                        v.folder_tags_input = Some(cx.new(|cx| {
                            let mut i = InputState::new(window, cx).placeholder(t!("Etiket1; Etiket2"));
                            i.set_value(joined, window, cx);
                            i
                        }));
                    }
                    if let Some(d) = l.desc {
                        v.desc_inputs = Some([&d.title, &d.subject, &d.tags, &d.comment, &d.authors].map(|s| mk_input(s, window, cx)));
                        v.desc_loaded = Some(d);
                    }
                    if let Some(d) = &v.drive {
                        v.label_loaded = d.label.clone();
                        // A placeholder, as an empty box is all but invisible on the card.
                        let label = d.label.clone();
                        // (on Linux the label is only shown: nothing writes it there yet)
                        v.label_input = (!cfg!(target_os = "linux")).then(|| cx.new(|cx| {
                            let mut i = InputState::new(window, cx).placeholder(t!("Etiket yok"));
                            i.set_value(label, window, cx);
                            i
                        }));
                    }
                    if let Some(result) = l.web_shortcut {
                        if let Ok(shortcut) = &result {
                            let input = mk_input(&shortcut.url, window, cx);
                            cx.observe(&input, |_, _, cx| cx.notify()).detach();
                            v.url_input = Some(input);
                            v.web_icon = shortcut.icon.clone();
                            v.web_icon_loaded = shortcut.icon.clone();
                        }
                        v.web_shortcut = Some(result);
                    }
                    if let Some(d) = l.link {
                        let mk = |s: &str, window: &mut Window, cx: &mut Context<Self>| {
                            let s = s.to_string();
                            cx.new(|cx| {
                                let mut i = InputState::new(window, cx);
                                i.set_value(s, window, cx);
                                i
                            })
                        };
                        v.link_inputs = Some(LinkInputs {
                            target: mk(&d.target, window, cx),
                            args: mk(&d.args, window, cx),
                            dir: mk(&d.working_dir, window, cx),
                            comment: mk(&d.comment, window, cx),
                        });
                        v.link_loaded = Some(d.clone());
                        v.link = Some(d);
                    }
                    if let Some(Ok(i)) = &l.info {
                        let mut acc = [None; 7];
                        merge_attrs(&mut acc, i.attrs, true);
                        v.attrs = attrs_from(acc);
                        if v.drive.is_none() {
                            v.start_details(i.is_dir, i.attrs, cx);
                        }
                    }
                    v.info = l.info;
                    cx.notify();
                });
            })
            .detach();
        } else {
            self.totals = Some(Totals::default());
            let paths = self.paths.clone();
            if let Some(first) = paths.first().cloned() {
                let task = cx.background_spawn(async move { rf_win::fileinfo::volume_caps(&first) });
                cx.spawn(async move |this, cx| {
                    let caps = task.await;
                    let _ = this.update(cx, |v, cx| {
                        v.caps = caps;
                        cx.notify();
                    });
                })
                .detach();
            }
            self.start_totals(true, cx);
        }
    }

    /// Counts a selection of several items. `read_attrs`: the attribute boxes are set from it too.
    fn start_totals(&mut self, read_attrs: bool, cx: &mut Context<Self>) {
        let paths = self.paths.clone();
        let cancel = self.cancel.clone();
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<(Totals, [Option<bool>; 7], bool)>();
        std::thread::Builder::new()
            .name("rf-props".into())
            .spawn(move || {
                let mut t = Totals::default();
                let mut acc = [None; 7];
                let mut first_file = true;
                let mut blocked = false;
                for (i, p) in paths.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(info) = rf_win::fileinfo::info_for_totals(p) else {
                        t.partial = true;
                        continue;
                    };
                    merge_attrs(&mut acc, info.attrs, i == 0);
                    for (all, ms) in t.dates.iter_mut().zip([info.created_ms, info.modified_ms]) {
                        *all = Some(all.unwrap_or(Some(ms)).filter(|first| *first == ms));
                    }
                    if info.is_dir {
                        t.sel_dirs += 1;
                        t.dirs += 1;
                        if let Some((fs, partial)) = folder_totals(p, info.attrs, &|| cancel.load(Ordering::Relaxed)) {
                            t.bytes += fs.bytes;
                            t.on_disk += fs.allocated.unwrap_or(fs.bytes);
                            t.allocation_missing |= cfg!(windows) && fs.allocated.is_none();
                            t.partial |= partial;
                            t.files += fs.files;
                            t.dirs += fs.dirs;
                        } else {
                            t.partial = true;
                        }
                    } else {
                        t.files += 1;
                        t.bytes += info.size;
                        t.on_disk += info.size_on_disk.unwrap_or(info.size);
                        let e = ext_of(p);
                        t.same_ext = match &t.same_ext {
                            _ if first_file => Some(Some(e)),
                            Some(Some(x)) if *x == e => Some(Some(e)),
                            _ => Some(None),
                        };
                        first_file = false;
                        if !blocked && rf_win::fileinfo::zone_blocked(p) {
                            blocked = true;
                        }
                    }
                    let _ = tx.unbounded_send((t.clone(), acc, blocked));
                }
                t.done = true;
                let _ = tx.unbounded_send((t, acc, blocked));
            })
            .ok();
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            let mut first = true;
            while let Some((t, acc, blocked)) = rx.next().await {
                let done = t.done;
                let ok = this
                    .update(cx, |v, cx| {
                        v.totals = Some(t);
                        v.show_dates_set();
                        v.blocked = blocked;
                        if read_attrs && (first || done) {
                            v.attrs = attrs_from(acc);
                        }
                        cx.notify();
                    })
                    .is_ok();
                first = false;
                if !ok {
                    break;
                }
            }
        })
        .detach();
    }

    /// The window was asked for again while it was open: its sizes are counted anew, as files may have come or gone since (#9365).
    /// The attribute boxes and the other fields keep what was changed in them. A count that still runs goes on.
    fn measure_again(&mut self, cx: &mut Context<Self>) {
        if self.single().is_some() {
            let running = matches!(self.folder, Some(None));
            if let Some(Ok(i)) = self.info.as_ref().filter(|_| !running && self.drive.is_none()) {
                if i.is_dir {
                    let attrs = i.attrs;
                    self.start_details(true, attrs, cx);
                    cx.notify();
                }
            }
        } else if self.totals.as_ref().is_some_and(|t| t.done) {
            self.start_totals(false, cx);
        }
    }

    /// Folder contents (folders) or media properties (files), after the basic info arrived.
    fn start_details(&mut self, is_dir: bool, attrs: u32, cx: &mut Context<Self>) {
        let Some(path) = self.single().map(Path::to_path_buf) else { return };
        let cancel = self.cancel.clone();
        if is_dir {
            self.folder = Some(None);
            let task = cx.background_spawn(async move {
                let cancelled = || cancel.load(Ordering::Relaxed);
                if let Some((archive, inner)) = crate::archive_view::split_inside(&path) {
                    crate::archive_view::folder_size(&archive, &inner, &cancelled).map(|fs| (fs, false))
                } else {
                    folder_totals(&path, attrs, &cancelled)
                }
            });
            cx.spawn(async move |this, cx| {
                let r = task.await;
                let _ = this.update(cx, |v, cx| {
                    v.folder = r.map(Some);
                    cx.notify();
                });
            })
            .detach();
        } else {
            let task = cx.background_spawn(async move { rf_win::fileinfo::keeping_access_time(&path, || rf_win::props::media_props(&path)) });
            cx.spawn(async move |this, cx| {
                let r = task.await;
                let _ = this.update(cx, |v, cx| {
                    v.media = r;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The Security tab reads the ACL when first shown.
    fn load_security(&mut self, cx: &mut Context<Self>) {
        if self.security.is_some() {
            return;
        }
        let p = self.paths[0].clone();
        let task = cx.background_spawn(async move { rf_win::security::read(&p).map_err(|e| format!("{e:#}")) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                #[cfg(target_os = "linux")]
                if let Ok(s) = &r {
                    let exec = rf_win::security::is_executable(s.mode);
                    v.executable = Some(exec);
                    v.executable_loaded = Some(exec);
                }
                v.security = Some(r);
                cx.notify();
            });
        })
        .detach();
        self.security = None;
    }

    /// A key press in the Shortcut key field (see hotkey_field.rs): sets or empties the combination, or says why it is not taken.
    /// Only the link's hot key changes; Apply writes it with the rest through the existing save.
    fn hotkey_decided(&mut self, d: rf_core::hotkey::Decision, cx: &mut Context<Self>) {
        use rf_core::hotkey::Decision;
        if let Some(l) = &mut self.link {
            match d {
                Decision::Clear => {
                    l.hotkey = 0;
                    self.hotkey.message = None;
                }
                Decision::Set(w) => {
                    l.hotkey = w;
                    self.hotkey.message = None;
                }
                Decision::Refused(r) => self.hotkey.message = Some(crate::recycle_text::refusal_text(r)),
            }
        }
        cx.notify();
    }

    fn link_now(&self, cx: &App) -> Option<rf_win::shortcut::Details> {
        let mut d = self.link.clone()?;
        if let Some(i) = &self.link_inputs {
            d.target = i.target.read(cx).value().trim().to_string();
            d.args = i.args.read(cx).value().to_string();
            d.working_dir = i.dir.read(cx).value().trim().to_string();
            d.comment = i.comment.read(cx).value().to_string();
        }
        Some(d)
    }

    fn url_now(&self, cx: &App) -> Option<String> {
        let Some(Ok(shortcut)) = &self.web_shortcut else { return None };
        let url = self.url_input.as_ref()?.read(cx).value().to_string();
        (url != shortcut.url).then_some(url)
    }

    /// The Details tab's writable fields as typed.
    fn desc_now(&self, cx: &App) -> Option<rf_win::props::Editable> {
        let i = self.desc_inputs.as_ref()?;
        let get = |n: usize| i[n].read(cx).value().trim().to_string();
        Some(rf_win::props::Editable { title: get(0), subject: get(1), tags: get(2), comment: get(3), authors: get(4) })
    }

    /// The folder's Windows tags as typed, when different from what was loaded (issue 6059).
    fn folder_tags_now(&self, cx: &App) -> Option<String> {
        let v = self.folder_tags_input.as_ref()?.read(cx).value().trim().to_string();
        (v != self.folder_tags_loaded).then_some(v)
    }

    /// The drive's label as typed, when it differs from the one it has.
    fn label_now(&self, cx: &App) -> Option<String> {
        let v = self.label_input.as_ref()?.read(cx).value().trim().to_string();
        (v != self.label_loaded).then_some(v)
    }

    fn renamed_to(&self, cx: &App) -> Option<String> {
        match (&self.name, self.single()) {
            (Some(n), Some(p)) => {
                let v = n.read(cx).value().trim().to_string();
                (v != file_name(p)).then_some(v)
            }
            _ => None,
        }
    }

    /// Characters Windows does not allow are tidied in the box when the setting is on, as in the file list's rename (issue 370).
    fn tidy_name_box(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !cx.global::<crate::settings::Settings>().fix_name_characters {
            return;
        }
        if let (Some(name), Some(path)) = (&self.name, self.single())
            && let Some(tidied) = tidied_name(&file_name(path), &name.read(cx).value())
        {
            name.update(cx, |name, cx| name.set_value(tidied, window, cx));
        }
    }

    /// The dates typed, when different from the ones there were. An error: one of them is no date.
    fn dates_now(&self, cx: &App) -> Result<Dates, ()> {
        let typed = |ix: usize| -> Result<Option<std::time::SystemTime>, ()> {
            let Some((input, was)) = &self.dates[ix] else { return Ok(None) };
            let text = input.read(cx).value();
            let text = text.trim();
            if text.is_empty() || text == was { Ok(None) } else { date_typed(text).map(Some).ok_or(()) }
        };
        Ok(Dates { created: typed(0)?, modified: typed(1)? })
    }

    /// A date's "Change…": the row becomes a text box.
    fn edit_date(&mut self, ix: usize, ms: i64, window: &mut Window, cx: &mut Context<Self>) {
        let text = date_text(ms);
        let input = cx.new(|cx| {
            let mut i = InputState::new(window, cx).placeholder("2026-12-31 14:30");
            i.set_value(text.clone(), window, cx);
            i
        });
        cx.observe(&input, |_, _, cx| cx.notify()).detach();
        input.update(cx, |i, cx| i.focus(window, cx));
        self.dates[ix] = Some((input, text));
        cx.notify();
    }

    /// The created, modified and accessed dates; the first two can be changed (issue 1301).
    fn render_dates(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        // (an archive keeps some of the three times or none, and a Linux file system may keep no creation time: the ones that
        // are not kept are left out, not shown empty; only 0 is "no time", a negative one is before 1970)
        let kept = |ms: i64| (ms != 0).then_some(Some(ms));
        let [created, modified, accessed] = match (&self.info, &self.totals) {
            (Some(Ok(i)), _) => [i.created_ms, i.modified_ms, i.accessed_ms].map(kept),
            // (several items: the date they share, or that they have several)
            (None, Some(t)) => [t.dates[0], t.dates[1], None],
            _ => return None,
        };
        let in_archive = self.in_archive();
        // (nothing changes a file inside an archive in its place, and Linux has no call for the created date)
        let dated = |ix: usize, id: &'static str, label: &'static str, ms: Option<Option<i64>>| {
            if let Some((input, _)) = &self.dates[ix] {
                return Some(field_row(p, label, input));
            }
            let ms = ms?;
            let text = ms.map_or_else(|| t!("Birden çok tarih").to_string(), format::datetime_full);
            if in_archive || (ix == 0 && cfg!(target_os = "linux")) {
                return Some(row(p, label, text));
            }
            let change = link_button(p, id, L::CalendarClock, t!("Değiştir…")).on_click(cx.listener(move |v, _, window, cx| v.edit_date(ix, ms.unwrap_or(0), window, cx)));
            Some(row_with(p, label, text, change.into_any_element()))
        };
        let rows: Vec<AnyElement> = [
            dated(0, "change-created", t!("Oluşturulma"), created),
            dated(1, "change-modified", t!("Değiştirilme"), modified),
            accessed.flatten().map(|ms| row(p, t!("Erişim"), format::datetime_full(ms))),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!rows.is_empty()).then(|| card(p, rows))
    }

    /// An edit that writes the file itself or something stored in it.
    fn file_dirty(&self, cx: &App) -> bool {
        self.renamed_to(cx).is_some()
            || self.attrs.changed()
            || self.dates_now(cx) != Ok(Dates::default())
            || (self.blocked && self.unblock)
            || self.link_now(cx) != self.link_loaded
            || self.url_now(cx).is_some()
            || self.web_icon != self.web_icon_loaded
            || self.folder_icon != self.folder_icon_loaded
            || self.folder_tags_now(cx).is_some()
            || self.desc_now(cx) != self.desc_loaded
            || self.label_now(cx).is_some()
            || self.executable != self.executable_loaded
    }

    fn dirty(&self, cx: &App) -> bool {
        self.file_dirty(cx) || self.compat != self.compat_loaded
    }

    /// Applies the edits on a helper thread; `close` closes the window when it worked.
    fn apply(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.tidy_name_box(window, cx);
        if !self.dirty(cx) {
            if close {
                window.remove_window();
            }
            return;
        }
        if !self.locked.allows(self.compat != self.compat_loaded, self.file_dirty(cx)) {
            // every write of this window is below this line
            self.error = Some(t!("Bu pencere kilitli: değişiklikler uygulanmaz").into());
            cx.notify();
            return;
        }
        let new_name = self.renamed_to(cx);
        if let Some(n) = &new_name {
            if let Err(e) = rf_core::rename::validate(n) {
                self.error = Some(crate::i18n::td(&e.to_string()).into());
                cx.notify();
                return;
            }
        }
        let Ok(dates) = self.dates_now(cx) else {
            self.error = Some(t!("Tarihi şöyle yazın: 2026-12-31 14:30").into());
            cx.notify();
            return;
        };
        // attribute bits to set / clear, compression and encryption to switch
        let a = self.attrs;
        let (mut set, mut clear) = (0u32, 0u32);
        for (flag, bit, inverted) in [(a.readonly, READONLY, false), (a.hidden, HIDDEN, false), (a.system, SYSTEM, false), (a.archive, ARCHIVE, false), (a.indexed, NOT_INDEXED, true)] {
            if let (true, Some(on)) = (flag.changed(), flag.now) {
                if on != inverted {
                    set |= bit;
                } else {
                    clear |= bit;
                }
            }
        }
        let compress = a.compressed.changed().then_some(a.compressed.now).flatten();
        let encrypt = a.encrypted.changed().then_some(a.encrypted.now).flatten();
        let recurse = self.recurse;
        let paths = self.paths.clone();
        let unblock = self.blocked && self.unblock;
        let link = self.link_now(cx).filter(|d| Some(d) != self.link_loaded.as_ref());
        let web_icon_changed = self.web_icon != self.web_icon_loaded;
        let web_shortcut = match (&self.web_shortcut, self.url_now(cx), web_icon_changed) {
            (Some(Ok(shortcut)), Some(url), _) => Some((shortcut.clone(), url, self.web_icon.clone())),
            (Some(Ok(shortcut)), None, true) => Some((shortcut.clone(), shortcut.url.clone(), self.web_icon.clone())),
            _ => None,
        };
        let compat = (self.compat != self.compat_loaded).then(|| (self.compat_exe.clone(), self.compat.clone()));
        let icon = (self.folder_icon != self.folder_icon_loaded).then(|| self.folder_icon.clone());
        let folder_tags_edit = self.folder_tags_now(cx).map(|raw| {
            let parsed: Vec<String> = raw.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            (raw, parsed)
        });
        let icon_changed = icon.is_some() || web_icon_changed;
        let desc = match (self.desc_loaded.clone(), self.desc_now(cx)) {
            (Some(was), Some(now)) if was != now => Some((was, now)),
            _ => None,
        };
        let label = self.label_now(cx);
        // Linux: the Security tab's executable checkbox (issue 4512).
        #[cfg(target_os = "linux")]
        let new_mode = match (self.executable, self.executable_loaded, &self.security) {
            (Some(on), Some(was), Some(Ok(s))) if on != was => Some(rf_win::security::executable_mode(s.mode, on)),
            _ => None,
        };
        // a mapped network drive's share: its name is changed as Explorer's Rename does, not on the server (issue 729)
        let network_share =
            self.drive.as_ref().filter(|d| d.kind == rf_win::drives::DriveKind::Network).and_then(|d| rf_win::drives::share_of(d.letter));
        let cancel = self.cancel.clone();
        self.busy = true;
        self.error = None;
        let task = cx.background_spawn(async move {
            let mut paths = paths;
            let named = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", file_name(p));
            // Avoid saving the URL when the requested rename already conflicts.
            if web_shortcut.is_some() {
                if let Some(n) = &new_name {
                    if name_taken(&paths[0], &paths[0].with_file_name(n)) {
                        return Err(t!("Bu adla bir öğe zaten var").to_string());
                    }
                }
            }
            if unblock {
                for p in &paths {
                    if !p.is_dir() {
                        rf_win::fileinfo::unblock(p).map_err(|e| named(p, &e))?;
                    }
                }
            }
            for p in &paths {
                let tree = recurse && p.is_dir();
                if set != 0 || clear != 0 {
                    if tree {
                        rf_win::fileinfo::set_attrs_tree(p, set, clear, &|| cancel.load(Ordering::Relaxed)).map_err(|e| named(p, &e))?;
                    } else {
                        rf_win::fileinfo::set_attrs(p, set, clear).map_err(|e| named(p, &e))?;
                    }
                }
                // (encryption and compression exclude each other: the one switched off first)
                let switches: Vec<(bool, bool)> = match (compress, encrypt) {
                    (Some(c), Some(e)) if c => vec![(false, e), (true, c)],
                    (Some(c), Some(e)) => vec![(true, c), (false, e)],
                    (Some(c), None) => vec![(true, c)],
                    (None, Some(e)) => vec![(false, e)],
                    (None, None) => vec![],
                };
                for (is_compress, on) in switches {
                    let items = if tree { walk(p, &cancel) } else { vec![p.clone()] };
                    for it in &items {
                        let r = if is_compress { rf_win::fileinfo::set_compressed(it, on) } else { rf_win::fileinfo::set_encrypted(it, on) };
                        r.map_err(|e| named(it, &e))?;
                    }
                }
            }
            #[cfg(target_os = "linux")]
            if let Some(mode) = new_mode
                && let Some(p) = paths.first()
            {
                rf_win::security::set_mode(p, mode).map_err(|e| named(p, &e))?;
            }
            let mut saved_web = None;
            if let Some((shortcut, url, web_icon)) = &web_shortcut {
                saved_web = Some(
                    rf_win::internet_shortcut::save(&paths[0], shortcut, url, web_icon.as_ref().map(|(f, i)| (f.as_str(), *i)))
                        .map_err(|e| named(&paths[0], &e))?,
                );
            }
            if let Some(d) = &link {
                if let Err(e) = rf_win::shortcut::save(&paths[0], d) {
                    if rf_win::shortcut::is_access_denied(&e) {
                        crate::admin_helper::save_shortcut(&paths[0], d)?;
                    } else {
                        return Err(named(&paths[0], &format!("{e:#}")));
                    }
                }
            }
            if let Some((was, now)) = &desc {
                rf_win::props::set_editable(&paths[0], was, now).map_err(|e| named(&paths[0], &format!("{e:#}")))?;
            }
            if let Some(l) = &label
                && let Some(share) = &network_share
            {
                rf_win::drives::set_mapped_label(share, l).map_err(|e| named(&paths[0], &e))?;
                rf_win::shell::notify_updated(&paths[0]);
            } else if let Some(l) = &label {
                // (a fixed drive needs an administrator: Windows says "access denied", we never elevate)
                rf_win::volume::set_label(&paths[0], l).map_err(|e| match e.kind() {
                    std::io::ErrorKind::PermissionDenied => t!("Bu sürücünün etiketini değiştirmek yönetici izni ister").to_string(),
                    _ => named(&paths[0], &e),
                })?;
            }
            if let Some((Some(exe), c)) = &compat {
                rf_win::compat::write(exe, c).map_err(|e| named(exe, &format!("{e:#}")))?;
            }
            if let Some(icon) = &icon {
                rf_win::folder_custom::set_folder_icon(&paths[0], icon.as_ref().map(|(f, i)| (f.as_str(), *i))).map_err(|e| named(&paths[0], &format!("{e:#}")))?;
                // the list and the tree show the new icon, not the one they kept (issues 65 and 349)
                crate::image_cache::folder_icon_changed(&paths[0]);
            }
            let tags_changed = folder_tags_edit.is_some();
            if let Some((_, tags)) = &folder_tags_edit {
                rf_win::folder_custom::set_folder_tags(&paths[0], tags).map_err(|e| named(&paths[0], &format!("{e:#}")))?;
            }
            // (after everything that writes into the file and gives it a new modified date)
            if dates != Dates::default() {
                let mut done = Vec::new();
                let set = paths.iter().try_for_each(|p| {
                    let was = rf_win::fileinfo::set_dates(p, dates).map_err(|e| named(p, &e))?;
                    done.push((p.clone(), was, dates));
                    Ok::<_, String>(())
                });
                // (also when one of them failed: the ones before it have their new dates)
                if !done.is_empty() {
                    crate::undo::push(crate::undo::UndoOp::Dated { items: done });
                }
                set?;
            }
            let mut renamed = None;
            if let Some(n) = new_name {
                let from = paths[0].clone();
                let to = from.with_file_name(&n);
                rename_item(&from, &to)?;
                renamed = Some((from, to.clone()));
                paths[0] = to;
            }
            Ok::<_, String>((paths, renamed, saved_web, tags_changed))
        });
        cx.spawn_in(window, async move |this, cx| {
            let r = task.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.busy = false;
                match r {
                    Ok((paths, renamed, saved_web, tags_changed)) => {
                        #[cfg(target_os = "linux")]
                        if let (Some(on), Some(was), Some(Ok(s))) = (v.executable, v.executable_loaded, &mut v.security)
                            && on != was
                        {
                            s.mode = rf_win::security::executable_mode(s.mode, on);
                        }
                        if let Some(shortcut) = saved_web {
                            v.web_icon = shortcut.icon.clone();
                            v.web_icon_loaded = shortcut.icon.clone();
                            v.web_shortcut = Some(Ok(shortcut));
                        }
                        if let Some((from, to)) = renamed {
                            crate::tags::renamed(cx, &[(from.clone(), to.clone())]);
                            crate::places::pins_follow(cx, &from, Some(&to));
                            crate::undo::push(crate::undo::UndoOp::Renamed { from, to });
                        }
                        items_changed(window.window_handle(), &paths);
                        if icon_changed {
                            // (the main window draws the folder too, in its list, its tree and its sidebar)
                            cx.refresh_windows();
                        }
                        v.paths = paths;
                        v.attrs.commit();
                        v.dates = [None, None];
                        v.dates_set = Dates { created: dates.created.or(v.dates_set.created), modified: dates.modified.or(v.dates_set.modified) };
                        v.show_dates_set();
                        v.recurse = false;
                        if v.unblock {
                            (v.blocked, v.unblock) = (false, false);
                        }
                        v.link_loaded = v.link_now(cx);
                        v.link = v.link_loaded.clone();
                        v.compat_loaded = v.compat.clone();
                        v.executable_loaded = v.executable;
                        v.folder_icon_loaded = v.folder_icon.clone();
                        if let Some(raw) = v.folder_tags_now(cx) {
                            v.folder_tags_loaded = raw;
                        }
                        if tags_changed {
                            cx.refresh_windows();
                        }
                        if v.desc_inputs.is_some() {
                            v.desc_loaded = v.desc_now(cx);
                        }
                        if let Some(l) = v.label_now(cx) {
                            v.label_loaded = l.clone();
                            if let Some(d) = &mut v.drive {
                                d.label = l;
                            }
                            crate::workspace::refresh_places_everywhere(cx);
                        }
                        if close {
                            window.remove_window();
                        }
                    }
                    Err(e) => v.error = Some(e.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_dates_set(&mut self) {
        for (ix, at) in [self.dates_set.created, self.dates_set.modified].into_iter().enumerate() {
            let Some(at) = at else { continue };
            let ms = chrono::DateTime::<chrono::Utc>::from(at).timestamp_millis();
            if let Some(Ok(i)) = &mut self.info {
                *(if ix == 0 { &mut i.created_ms } else { &mut i.modified_ms }) = ms;
            }
            if let Some(t) = &mut self.totals {
                t.dates[ix] = Some(Some(ms));
            }
        }
    }

    /// Items inside an archive: Windows has no file to show (issue 1271), so its Properties link is not offered.
    fn in_archive(&self) -> bool {
        self.paths.iter().any(|p| crate::archive_view::split_inside(p).is_some())
    }

    fn windows_properties(&self) {
        let paths = self.paths.clone();
        rf_win::sta::run(move |hwnd| {
            // Several items: Windows' one dialog for all of them, through their shared menu's Properties, as File Explorer opens it.
            // WHY (issue 1137): the link opened only the first item's properties, so the Details tab's "(multiple values)" and
            // "Remove properties and personal information" could not be used on a selection.
            if paths.len() > 1 {
                match rf_win::ctxmenu::invoke_verb(hwnd, &rf_win::ctxmenu::ShellTarget::Items(paths.clone()), "properties", (0, 0)) {
                    Ok(()) => return,
                    Err(e) => log::warn!("Windows properties of {} items: {e:#}; the first one's instead", paths.len()),
                }
            }
            let _ = rf_win::shell::properties(&paths[0]);
        });
    }

    /// The HWND of this window, for dialogs it owns.
    fn hwnd(window: &Window) -> isize {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => 0,
        }
    }

    /// Linux has no chooser of its own to hand this to (the portal's needs a window of the desktop's toolkit to sit on): the programs
    /// for the type are a menu, the way "Open with" lists them, and the one picked becomes the type's default.
    #[cfg(target_os = "linux")]
    fn change_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::fluent_menu::{self, Item, Menu, MenuIcon};
        let Some(ext) = self.single().and_then(|p| p.extension()).and_then(|e| e.to_str()).map(str::to_owned) else { return };
        let at = window.mouse_position();
        let task = cx.background_spawn({
            let ext = ext.clone();
            async move { (rf_win::openwith::handlers(&ext), rf_win::openwith::other_apps(&ext)) }
        });
        let view = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let (apps, others) = task.await;
            let _ = cx.update(|window, cx| {
                // (the first program offered is the one in use now: it is checked)
                let mut items: Vec<Item> = apps.iter().enumerate().map(|(i, app)| default_app_row(app, i == 0, &ext, view.clone(), cx)).collect();
                if !others.is_empty() {
                    let rows: Vec<Item> = others.iter().map(|app| default_app_row(app, false, &ext, view.clone(), cx)).collect();
                    items.push(Item::sub(t!("Başka bir uygulama seç"), MenuIcon::Lucide(L::LayoutGrid), rows));
                }
                if !items.is_empty() {
                    fluent_menu::show(Menu { quick: Vec::new(), items }, at, window, cx);
                }
            });
        })
        .detach();
    }

    /// Windows' "Open with" chooser for the type; the new default shows when it closes.
    #[cfg(not(target_os = "linux"))]
    fn change_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.single().map(Path::to_path_buf) else { return };
        let owner = Self::hwnd(window);
        let (tx, rx) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |_| {
            #[cfg(windows)]
            let _ = rf_win::shell::open_with_dialog(windows::Win32::Foundation::HWND(owner as *mut _), &p);
            #[cfg(not(windows))]
            let _ = rf_win::shell::open_with_dialog(owner, &p);
            let _ = tx.send(rf_win::fileinfo::opens_with(&p));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(app) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    if let Some(Ok(i)) = &mut v.info {
                        i.opens_with = app;
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Windows' "Change Icon" dialog; `apply` takes the choice to the shortcut, web shortcut or folder.
    fn pick_icon(&mut self, start: (String, i32), target: IconTarget, window: &mut Window, cx: &mut Context<Self>) {
        let owner = Self::hwnd(window);
        let (tx, rx) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |_| {
            #[cfg(windows)]
            let res = rf_win::folder_custom::pick_icon(windows::Win32::Foundation::HWND(owner as *mut _), &start.0, start.1);
            #[cfg(not(windows))]
            let res = rf_win::folder_custom::pick_icon(owner, &start.0, start.1);
            let _ = tx.send(res);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some((file, index))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    match target {
                        IconTarget::Link => {
                            if let Some(d) = &mut v.link {
                                d.icon = file;
                                d.icon_index = index;
                            }
                        }
                        IconTarget::WebLink => v.web_icon = Some((file, index)),
                        IconTarget::Folder => v.folder_icon = Some((file, index)),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn entry(&self) -> Option<Entry> {
        let p = self.single()?;
        let Some(Ok(i)) = &self.info else { return None };
        let kind = if i.is_dir { EntryKind::Dir } else { EntryKind::File };
        Some(Entry::new(&file_name(p), kind, i.size, i.modified_ms, i.created_ms, i.attrs))
    }

    fn is_dir(&self) -> bool {
        matches!(&self.info, Some(Ok(i)) if i.is_dir)
    }

    fn pages(&self) -> Vec<(Page, &'static str)> {
        let mut pages = vec![(Page::General, t!("Genel"))];
        // an item inside an archive has no file of its own: security, details, sharing and hashes all read the disk (issue 1271)
        if self.in_archive() {
            return pages;
        }
        let Some(path) = self.single() else { return pages };
        let Some(Ok(info)) = &self.info else { return pages };
        if self.link.is_some() {
            pages.push((Page::Shortcut, t!("Kısayol")));
        }
        if self.web_shortcut.is_some() {
            pages.push((Page::WebShortcut, t!("Kısayol")));
        }
        if self.compat_exe.is_some() {
            pages.push((Page::Compat, t!("Uyumluluk")));
        }
        pages.push((Page::Security, t!("Güvenlik")));
        if !info.is_dir {
            pages.push((Page::Details, t!("Ayrıntılar")));
        }
        if self.signatures.is_some() {
            pages.push((Page::Signatures, t!("Dijital imzalar")));
        }
        if info.is_dir {
            pages.push((Page::Sharing, t!("Paylaşım")));
            if self.drive.is_none() && !is_root(path) {
                pages.push((Page::Customize, t!("Özelleştir")));
            }
        } else {
            pages.push((Page::Hashes, t!("Karmalar")));
        }
        pages
    }

    // ---------- rendering ----------

    fn render_general(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if let Some(d) = &self.drive {
            return self.render_drive(d, p, cx);
        }
        let mut out = Vec::new();
        let mut card1 = Vec::new();
        if let Some(path) = self.single() {
            match &self.info {
                None => card1.push(row(p, t!("Durum"), t!("Yükleniyor…").into())),
                Some(Err(e)) => card1.push(row(p, t!("Hata"), e.clone())),
                Some(Ok(i)) => {
                    if let Some(e) = self.entry() {
                        let ext = ext_of(path);
                        // The name Windows gives the type wins. It is the name Explorer shows for an archive.
                        // Our own label stays for a type Windows has no name for and for a folder.
                        let label = i.type_name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| crate::icons::type_label(&e).to_string());
                        let label = if i.is_dir || ext.is_empty() { label } else { format!("{label} (.{ext})") };
                        card1.push(row(p, t!("Tür"), label));
                    }
                    // a program or shortcut runs itself: Windows shows its description there
                    let runs = matches!(ext_of(path).as_str(), "exe" | "com" | "scr" | "lnk" | "bat" | "cmd" | "msi" | "url");
                    if let Some(d) = self.pe.as_ref().and_then(|pe| pe.description.clone()).filter(|_| runs) {
                        card1.push(row(p, t!("Açıklama"), d));
                    }
                    if !i.is_dir && !runs && !self.in_archive() {
                        let app = i.opens_with.clone().unwrap_or_else(|| t!("Seçilmedi").to_string());
                        card1.push(row_with(
                            p,
                            t!("Birlikte açılır"),
                            app,
                            link_button(p, "change-app", L::AppWindow, t!("Değiştir…")).on_click(cx.listener(|v, _, window, cx| v.change_app(window, cx))).into_any_element(),
                        ));
                    }
                    let loc = path.parent().map(|d| breakable(&d.to_string_lossy())).unwrap_or_default();
                    card1.push(row(p, t!("Konum"), loc));
                    if i.is_dir {
                        let (size, contents) = match &self.folder {
                            Some(Some((fs, _))) => (
                                crate::preview::size_and_bytes(fs.bytes),
                                format!("{} {}, {} {}", group(fs.files), t!("dosya"), group(fs.dirs), t!("klasör")),
                            ),
                            Some(None) if self.folder.is_some() => (t!("Hesaplanıyor…").into(), t!("Hesaplanıyor…").into()),
                            _ => ("—".into(), "—".into()),
                        };
                        card1.push(row(p, t!("Boyut"), size));
                        if let Some(d) = self.folder.as_ref().and_then(|f| f.as_ref()).and_then(|(fs, _)| fs.allocated) {
                            card1.push(row(p, t!("Disk üzerindeki boyut"), crate::preview::size_and_bytes(d)));
                        }
                        card1.push(row(p, t!("İçerik"), contents));
                        if matches!(self.folder, Some(Some((_, true)))) {
                            card1.push(row(p, t!("Durum"), t!("Klasör taraması sınırlıydı; sonuçlar eksik olabilir.").into()));
                        }
                    } else {
                        card1.push(row(p, t!("Boyut"), crate::preview::size_and_bytes(i.size)));
                        if let Some(d) = i.size_on_disk {
                            card1.push(row(p, t!("Disk üzerindeki boyut"), crate::preview::size_and_bytes(d)));
                        }
                    }
                }
            }
        } else if let Some(t) = &self.totals {
            let dir = self.paths[0].parent().map(|d| breakable(&d.to_string_lossy())).unwrap_or_default();
            let sel_files = (self.paths.len() as u64).saturating_sub(t.sel_dirs);
            card1.push(row(p, t!("Seçim"), format!("{} {}, {} {}", group(sel_files), t!("dosya"), group(t.sel_dirs), t!("klasör"))));
            let kind = match (&t.same_ext, t.sel_dirs) {
                (Some(Some(e)), 0) if !e.is_empty() => format!("{} .{e}", t!("Tümü şu türde:")),
                (_, d) if d as usize == self.paths.len() => t!("Tümü klasör").to_string(),
                _ => t!("Birden çok tür").to_string(),
            };
            card1.push(row(p, t!("Tür"), kind));
            card1.push(row(p, t!("Konum"), format!("{} {dir}", t!("Tümü şurada:"))));
            let suffix = if t.done { String::new() } else { format!(" — {}", t!("hesaplanıyor…")) };
            card1.push(row(p, t!("Boyut"), format!("{}{suffix}", crate::preview::size_and_bytes(t.bytes))));
            if !t.allocation_missing {
                card1.push(row(p, t!("Disk üzerindeki boyut"), format!("{}{suffix}", crate::preview::size_and_bytes(t.on_disk))));
            }
            card1.push(row(p, t!("İçerik"), format!("{} {}, {} {}", group(t.files), t!("dosya"), group(t.dirs), t!("klasör"))));
            if t.partial {
                card1.push(row(p, t!("Durum"), t!("Klasör taraması sınırlıydı; sonuçlar eksik olabilir.").into()));
            }
        }
        out.push(card(p, card1));

        out.extend(self.render_dates(p, cx));

        // (the attributes of an item inside an archive cannot be set: there is no file to set them on)
        if !self.in_archive() {
            out.push(self.render_attrs(p, cx));
        }

        if self.blocked {
            let on = self.unblock;
            out.push(card(
                p,
                vec![
                    section(p, t!("Güvenlik")),
                    note(p, t!("Bu dosya başka bir bilgisayardan geldi. Windows, bilgisayarınızı korumak için onu engelleyebilir.")),
                    check_row(p, "unblock", t!("Engellemeyi kaldır"), Some(on), cx.listener(move |v, _, _, cx| {
                        v.unblock = !on;
                        cx.notify();
                    })),
                ],
            ));
        }
        out.push(
            link_button(p, "win-props", L::ExternalLink, t!("Windows özellikleri (önceki sürümler ve diğerleri)…"))
                .when(no_windows_properties(self.in_archive()), |d| d.hidden()).on_click(cx.listener(|v, _, _, _| v.windows_properties()))
                .into_any_element(),
        );
        out
    }

    fn render_attrs(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let a = self.attrs;
        // (what the background reads found: asking the disk here, on every frame, froze the app on a network drive that does not answer)
        let dir = self.is_dir() || self.totals.as_ref().is_some_and(|t| t.sel_dirs > 0);
        let flag = |id: &'static str, label: &'static str, f: Flag, pick: fn(&mut Attrs) -> &mut Flag, cx: &mut Context<Self>| {
            check_row(p, id, label, f.now, cx.listener(move |v, _, _, cx| {
                pick(&mut v.attrs).toggle();
                // compression and encryption exclude each other, as in Windows
                if id == "comp" && v.attrs.compressed.now == Some(true) {
                    v.attrs.encrypted.now = Some(false);
                }
                if id == "enc" && v.attrs.encrypted.now == Some(true) {
                    v.attrs.compressed.now = Some(false);
                }
                cx.notify();
            }))
        };
        let mut rows = vec![
            section(p, t!("Öznitelikler")),
            flag("ro", if dir { t!("Salt okunur (yalnızca klasördeki dosyalar için geçerlidir)") } else { t!("Salt okunur") }, a.readonly, |a| &mut a.readonly, cx),
            flag("hid", t!("Gizli"), a.hidden, |a| &mut a.hidden, cx),
            flag("sys", t!("Sistem özniteliği"), a.system, |a| &mut a.system, cx),
        ];
        let open = self.advanced_open;
        rows.push(
            rf_ui::a11y::toggle_button(h_flex().id("adv"), t!("Gelişmiş öznitelikler"), open)
                .gap_1p5()
                .py(px(6.))
                .items_center()
                .text_sm()
                .text_color(p.accent)
                .cursor_pointer()
                .hover(|s| s.opacity(0.8))
                .child(Icon::new(if open { L::ChevronDown } else { L::ChevronRight }).size(icon::SM))
                .child(t!("Gelişmiş öznitelikler"))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.advanced_open = !open;
                    cx.notify();
                }))
                .into_any_element(),
        );
        if open {
            rows.push(flag("arch", if dir { t!("Klasör arşivlenmeye hazır") } else { t!("Dosya arşivlenmeye hazır") }, a.archive, |a| &mut a.archive, cx));
            rows.push(flag(
                "idx",
                if dir { t!("Bu klasördeki dosyaların içeriğinin dizinlenmesine izin ver") } else { t!("Bu dosyanın içeriğinin dizinlenmesine izin ver") },
                a.indexed,
                |a| &mut a.indexed,
                cx,
            ));
            if self.caps.0 {
                rows.push(flag("comp", t!("Disk alanından tasarruf etmek için içeriği sıkıştır"), a.compressed, |a| &mut a.compressed, cx));
            }
            if self.caps.1 {
                rows.push(flag("enc", t!("Verileri korumak için içeriği şifrele"), a.encrypted, |a| &mut a.encrypted, cx));
            }
        }
        if dir && self.attrs.changed() {
            let on = self.recurse;
            rows.push(check_row(p, "recurse", t!("Değişiklikleri alt klasörlere ve dosyalara da uygula"), Some(on), cx.listener(move |v, _, _, cx| {
                v.recurse = !on;
                cx.notify();
            })));
        }
        card(p, rows)
    }

    fn render_drive(&self, d: &rf_win::drives::Drive, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use rf_win::drives::DriveKind;
        let kind = match d.kind {
            DriveKind::Removable => t!("Çıkarılabilir disk"),
            DriveKind::Network => t!("Ağ sürücüsü"),
            DriveKind::Optical => t!("CD/DVD sürücüsü"),
            _ => t!("Yerel Disk"),
        };
        let cloud_mount = crate::places::is_google_drive_mount(d);
        let used = d.total.saturating_sub(d.free);
        let frac = d.used_fraction().clamp(0.0, 1.0);
        let bytes = |n: u64| crate::preview::size_and_bytes(n);
        let swatch = |c: Hsla| div().size(px(12.)).rounded(px(3.)).bg(c).flex_shrink_0();
        let full = frac > 0.9;
        let used_color = if full { p.danger } else { p.accent };
        let mut out = vec![card(
            p,
            vec![
                row(p, t!("Tür"), kind.to_string()),
                row(p, t!("Dosya sistemi"), if d.fs.is_empty() { "—".into() } else { d.fs.clone() }),
                match &self.label_input {
                    Some(input) => h_flex()
                        .w_full()
                        .gap_3()
                        .items_center()
                        .py(px(4.))
                        .text_sm()
                        // "Etiket" alone is a file's tag; a drive has a volume label.
                        .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(t!("Birim etiketi")))
                        .child(text_field(p, input))
                        .into_any_element(),
                    None => row(p, t!("Birim etiketi"), if d.label.is_empty() { "—".into() } else { d.label.clone() }),
                },
            ],
        )];
        out.push(if d.no_media {
            card(
                p,
                vec![
                    row(p, t!("Durum"), if cfg!(target_os = "linux") { t!("Bağlanmamış") } else { t!("Sürücüde medya yok") }.to_string()),
                    row(p, t!("Kapasite"), if d.total > 0 { bytes(d.total) } else { "—".into() }),
                ],
            )
        } else if cloud_mount {
            card(p, vec![div().py(px(7.)).text_sm().text_color(p.text_secondary).child(t!("Bulut kotası için Google One’a bakın")).into_any_element()])
        } else { card(
            p,
            vec![
                h_flex().gap_3().py(px(7.)).text_sm().items_center().child(swatch(used_color)).child(div().w(px(120.)).text_color(p.text_secondary).child(t!("Kullanılan alan"))).child(bytes(used)).into_any_element(),
                // edged like the bar's empty part, or it is all but invisible on the dark card
                h_flex().gap_3().py(px(7.)).text_sm().items_center().child(swatch(p.hover).border_1().border_color(p.border)).child(div().w(px(120.)).text_color(p.text_secondary).child(t!("Boş alan"))).child(bytes(d.free)).into_any_element(),
                h_flex().gap_3().py(px(7.)).text_sm().items_center().child(div().size(px(12.))).child(div().w(px(120.)).text_color(p.text_secondary).child(t!("Kapasite"))).child(bytes(d.total)).into_any_element(),
                // how full: a bar like the sidebar's, larger, with its figure under it in the same card row
                v_flex()
                    .child(
                        div()
                            .mt_2()
                            .mb_1()
                            .h(px(14.))
                            .w_full()
                            .rounded(px(7.))
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .child(div().h_full().rounded(px(7.)).bg(used_color).w(relative(frac))),
                    )
                    .child(div().pb_1().text_xs().text_color(p.text_secondary).child(format!("{} {}", t!("Dolu:"), crate::i18n::pct(frac * 100.0))))
                    .into_any_element(),
            ],
        ) });
        if !d.no_media && !cloud_mount && d.kind != DriveKind::Network && d.kind != DriveKind::Optical {
            let letter = d.letter;
            out.push(
                link_button(p, "cleanup", L::Eraser, t!("Disk Temizleme…"))
                    .on_click(move |_, _, _| {
                        // cleanmgr runs as the user; only its "system files" button asks for more
                        let _ = std::process::Command::new("cleanmgr.exe").arg(format!("/d{letter}")).spawn();
                    })
                    .into_any_element(),
            );
        }
        out.push(
            link_button(p, "win-props", L::ExternalLink, t!("Windows özellikleri (araçlar, donanım, kota)…"))
                .when(no_windows_properties(self.in_archive()), |d| d.hidden()).on_click(cx.listener(|v, _, _, _| v.windows_properties()))
                .into_any_element(),
        );
        out
    }

    fn render_web_shortcut(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match (&self.web_shortcut, &self.url_input) {
            (Some(Ok(_)), Some(input)) => {
                let current = match &self.web_icon {
                    Some((f, i)) => format!("{}, {i}", file_name(Path::new(f))),
                    None => t!("Varsayılan").to_string(),
                };
                let start = self.web_icon.clone().unwrap_or_else(|| (r"%SystemRoot%\System32\shell32.dll".to_string(), 13));
                let custom = self.web_icon.is_some();
                vec![
                    card(p, vec![
                        h_flex().w_full().gap_3().items_center().py(px(4.)).text_sm()
                            .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child("URL"))
                            .child(text_field(p, input)).into_any_element()
                    ]),
                    card(p, vec![
                        row(p, t!("Simge"), current),
                        h_flex()
                            .gap_4()
                            .py_1()
                            .child(link_button(p, "url-icon", L::Palette, t!("Simge değiştir…")).on_click(cx.listener(move |v, _, window, cx| v.pick_icon(start.clone(), IconTarget::WebLink, window, cx))))
                            .when(custom, |d| {
                                d.child(link_button(p, "url-icon-reset", L::RotateCcw, t!("Varsayılana geri yükle")).on_click(cx.listener(|v, _, _, cx| {
                                    v.web_icon = None;
                                    cx.notify();
                                })))
                            })
                            .into_any_element(),
                    ]),
                ]
            }
            (Some(Err(e)), _) => vec![card(p, vec![row(p, t!("Hata"), e.clone())])],
            _ => vec![],
        }
    }

    fn render_shortcut(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let (Some(d), Some(inp)) = (&self.link, &self.link_inputs) else { return vec![] };
        let target = PathBuf::from(rf_win::localized::expand_env(&d.target));
        let target_type = if d.target.is_empty() {
            t!("Kabuk öğesi").to_string()
        } else if target.is_dir() {
            t!("Dosya klasörü").to_string()
        } else {
            match ext_of(&target).as_str() {
                "exe" | "com" | "bat" | "cmd" => t!("Uygulama").to_string(),
                "" => t!("Dosya").to_string(),
                e => format!("{} (.{e})", t!("Dosya")),
            }
        };
        let target_dir = target.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let field = |label: &'static str, input: &Entity<InputState>| {
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .py(px(4.))
                .text_sm()
                .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(label))
                .child(text_field(p, input))
                .into_any_element()
        };
        let show = d.show;
        const RUN: [(i32, &str); 3] = [(1, "Normal pencere"), (7, "Simge durumunda"), (3, "Ekranı kaplamış")];
        let current = RUN.iter().find(|(v, _)| *v == show).map_or(RUN[0].1, |(_, l)| l);
        let me = cx.entity().downgrade();
        let run_box = select_box("lnk-run", p, crate::i18n::t(current), move |_| {
            RUN.iter()
                .map(|&(value, label)| {
                    let me = me.clone();
                    Choice::new(crate::i18n::t(label), value == show || (value == 1 && !matches!(show, 3 | 7)), move |_, cx| {
                        let _ = me.update(cx, |v, cx| {
                            if let Some(d) = &mut v.link {
                                d.show = value;
                            }
                            cx.notify();
                        });
                    })
                })
                .collect()
        });
        // one box for the two settings that start a shortcut elevated (issue 3880): the shortcut's own flag and the
        // target program's per-user compatibility setting; the all-users setting is only read
        let link_admin = d.run_as_admin;
        let compat_admin = self.compat.run_as_admin;
        let admin_on = admin_box(link_admin, compat_admin, self.compat_all_users.run_as_admin);
        let icon_start = if d.icon.is_empty() { (d.target.clone(), 0) } else { (d.icon.clone(), d.icon_index) };
        let icon_text = if d.icon.is_empty() { t!("Hedefin simgesi").to_string() } else { format!("{}, {}", file_name(Path::new(&d.icon)), d.icon_index) };
        let hotkey_row = {
            let me = cx.entity().downgrade();
            let focus = self.hotkey.focus.clone();
            crate::hotkey_field::row(p, &self.hotkey, t!("Kısayol tuşu"), d.hotkey, move |window, cx| {
                let me = me.clone();
                crate::hotkey_field::arm(&focus, std::rc::Rc::new(move |dec, _, cx| { let _ = me.update(cx, |v, cx| v.hotkey_decided(dec, cx)); }), window, cx);
            })
        };
        let mut link_card: Vec<AnyElement> = vec![
            field(t!("Hedef"), &inp.target),
            field(t!("Bağımsız değişkenler"), &inp.args),
            field(t!("Başlangıç yeri"), &inp.dir),
            field(t!("Yorum"), &inp.comment),
            hotkey_row,
            h_flex()
                .w_full()
                .gap_3()
                .items_center()
                .py(px(6.))
                .text_sm()
                .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(t!("Çalıştır")))
                .child(div().flex_1().min_w_0().child(run_box))
                .into_any_element(),
            check_row(p, "lnk-admin", t!("Yönetici olarak çalıştır"), admin_on, cx.listener(move |v, _, _, cx| {
                if admin_on.is_some() {
                    let (link, compat) = admin_click(link_admin, compat_admin);
                    if let Some(d) = &mut v.link {
                        d.run_as_admin = link;
                    }
                    v.compat.run_as_admin = compat;
                    cx.notify();
                }
            })),
        ];
        if admin_on.is_none() {
            // the all-users compatibility setting still runs it as administrator; RustyFiles writes this user's settings only
            link_card.push(note(p, t!("Bu program tüm kullanıcılar için yönetici olarak çalıştırılıyor; Windows özelliklerinden kapatabilirsiniz.")));
        }
        let t2 = target.clone();
        vec![
            card(
                p,
                vec![
                    row(p, t!("Hedef türü"), target_type),
                    row(p, t!("Hedef konumu"), if target_dir.is_empty() { "—".into() } else { target_dir }),
                ],
            ),
            card(p, link_card),
            card(
                p,
                vec![
                    row(p, t!("Simge"), icon_text),
                    h_flex()
                        .gap_4()
                        .py_1()
                        .child(link_button(p, "lnk-icon", L::Palette, t!("Simge değiştir…")).on_click(cx.listener(move |v, _, window, cx| v.pick_icon(icon_start.clone(), IconTarget::Link, window, cx))))
                        .child(link_button(p, "lnk-open", L::FolderOpen, t!("Dosya konumunu aç")).on_click(move |_, _, cx| {
                            let dir = t2.parent().map(Path::to_path_buf).unwrap_or_else(|| t2.clone());
                            crate::workspace::route_ipc(dir.to_string_lossy().into_owned(), cx);
                        }))
                        .into_any_element(),
                ],
            ),
        ]
    }

    fn render_compat(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use rf_win::compat::{Color, Dpi, Mode};
        let Some(exe) = &self.compat_exe else { return vec![] };
        let c = &self.compat;
        let me = cx.entity().downgrade();
        let set = move |f: Box<dyn Fn(&mut Compat)>| {
            let me = me.clone();
            move |_: &mut Window, cx: &mut App| {
                let _ = me.update(cx, |v, cx| {
                    f(&mut v.compat);
                    cx.notify();
                });
            }
        };
        let toggle = |id: &'static str, label: &'static str, on: bool, f: fn(&mut Compat), cx: &mut Context<Self>| {
            check_row(p, id, label, Some(on), cx.listener(move |v, _, _, cx| {
                f(&mut v.compat);
                cx.notify();
            }))
        };
        let mode = c.mode;
        let mode_box = {
            let set = set.clone();
            select_box("compat-mode", p, mode.unwrap_or(Mode::Win8).label(), move |_| {
                Mode::ALL.iter().map(|m| {
                    let m = *m;
                    Choice::new(m.label(), mode == Some(m), set(Box::new(move |c| c.mode = Some(m))))
                }).collect()
            })
        };
        let color = c.color;
        let color_box = {
            let set = set.clone();
            let label = |c: Color| match c {
                Color::C256 => t!("8 bit (256) renk"),
                Color::C16Bit => t!("16 bit (65536) renk"),
            };
            select_box("compat-color", p, label(color.unwrap_or(Color::C256)), move |_| {
                [Color::C256, Color::C16Bit].iter().map(|k| {
                    let k = *k;
                    Choice::new(label(k), color == Some(k), set(Box::new(move |c| c.color = Some(k))))
                }).collect()
            })
        };
        let dpi = c.dpi;
        let dpi_box = {
            let set = set.clone();
            let label = |d: Dpi| match d {
                Dpi::Application => t!("Uygulama"),
                Dpi::System => t!("Sistem"),
                Dpi::SystemEnhanced => t!("Sistem (Gelişmiş)"),
            };
            select_box("compat-dpi", p, label(dpi.unwrap_or(Dpi::Application)), move |_| {
                [Dpi::Application, Dpi::System, Dpi::SystemEnhanced].iter().map(|k| {
                    let k = *k;
                    Choice::new(label(k), dpi == Some(k), set(Box::new(move |c| c.dpi = Some(k))))
                }).collect()
            })
        };
        let indent = |e: AnyElement, on: bool| div().pl(px(30.)).pb_1().when(!on, |d| d.opacity(0.5)).child(e).into_any_element();
        let mut out = Vec::new();
        if self.link.is_some() {
            out.push(note(p, &format!("{} {}", t!("Bu ayarlar kısayolun hedefi için geçerlidir:"), breakable(&exe.to_string_lossy()))));
        }
        out.push(card(
            p,
            vec![
                section(p, t!("Uyumluluk modu")),
                toggle("c-mode", t!("Bu programı şunun için uyumluluk modunda çalıştır:"), mode.is_some(), |c| c.mode = if c.mode.is_some() { None } else { Some(Mode::Win8) }, cx),
                indent(mode_box, mode.is_some()),
            ],
        ));
        out.push(card(
            p,
            vec![
                section(p, t!("Ayarlar")),
                toggle("c-color", t!("Azaltılmış renk modu"), color.is_some(), |c| c.color = if c.color.is_some() { None } else { Some(Color::C256) }, cx),
                indent(color_box, color.is_some()),
                toggle("c-640", t!("640 × 480 ekran çözünürlüğünde çalıştır"), c.res_640, |c| c.res_640 = !c.res_640, cx),
                toggle("c-fso", t!("Tam ekran iyileştirmelerini devre dışı bırak"), c.disable_fso, |c| c.disable_fso = !c.disable_fso, cx),
                toggle("c-admin", t!("Bu programı yönetici olarak çalıştır"), c.run_as_admin, |c| c.run_as_admin = !c.run_as_admin, cx),
                toggle("c-restart", t!("Bu programı yeniden başlatma için kaydet"), c.register_restart, |c| c.register_restart = !c.register_restart, cx),
                toggle("c-icc", t!("Eski görüntü ICC renk yönetimini kullan"), c.legacy_icc, |c| c.legacy_icc = !c.legacy_icc, cx),
            ],
        ));
        out.push(card(
            p,
            vec![
                section(p, t!("Yüksek DPI")),
                toggle("c-dpi", t!("Yüksek DPI ölçeklendirme davranışını geçersiz kıl. Ölçeklendirmeyi yapan:"), dpi.is_some(), |c| c.dpi = if c.dpi.is_some() { None } else { Some(Dpi::Application) }, cx),
                indent(dpi_box, dpi.is_some()),
            ],
        ));
        out.push(note(
            p,
            if self.compat_all_users != Compat::default() {
                t!("Ayarlar yalnızca sizin hesabınız için kaydedilir. Bu program için tüm kullanıcılara ait ayarlar da var; onları Windows özelliklerinden değiştirebilirsiniz.")
            } else {
                t!("Ayarlar yalnızca sizin hesabınız için kaydedilir.")
            },
        ));
        out
    }

    /// Linux's permissions: owner, group, the mode, and a checkbox for the executable bit (issue 4512).
    #[cfg(target_os = "linux")]
    fn render_security(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let s = match &self.security {
            None => return vec![note(p, t!("Yükleniyor…"))],
            Some(Err(e)) => return vec![card(p, vec![row(p, t!("Hata"), e.clone())]), self.win_props_link(p, cx)],
            Some(Ok(s)) => s,
        };
        let mut out = posix_security(p, &self.paths[0], s);
        if !self.is_dir() {
            let on = self.executable.unwrap_or_else(|| rf_win::security::is_executable(s.mode));
            out.push(card(
                p,
                vec![
                    check_row(p, "sec-exec", t!("Çalıştırılabilir"), Some(on), cx.listener(move |v, _, _, cx| {
                        v.executable = Some(!on);
                        cx.notify();
                    })),
                    note(p, t!("Açınca dosyayı sahibi ve onu okuyabilen herkes çalıştırabilir. Kapatınca çalıştırma izinleri kaldırılır.")),
                ],
            ));
        }
        out
    }

    /// Who may do what in the Windows ACL, and the owner.
    #[cfg(not(target_os = "linux"))]
    fn render_security(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        use rf_win::security::{RIGHTS, Right};
        let s = match &self.security {
            None => return vec![note(p, t!("Yükleniyor…"))],
            Some(Err(e)) => return vec![card(p, vec![row(p, t!("Hata"), e.clone())]), self.win_props_link(p, cx)],
            Some(Ok(s)) => s,
        };
        let is_dir = self.is_dir();
        let mut out = vec![card(
            p,
            vec![
                row(p, t!("Nesne adı"), breakable(&self.paths[0].to_string_lossy())),
                row(p, t!("Sahip"), s.owner.clone().unwrap_or_else(|| "—".into())),
            ],
        )];
        if s.null_dacl {
            out.push(note(p, t!("Bu öğenin izin listesi yok: herkes her şeyi yapabilir.")));
            out.push(self.win_props_link(p, cx));
            return out;
        }
        let sel = self.sec_sel.min(s.entries.len().saturating_sub(1));
        let mut list = vec![section(p, t!("Grup veya kullanıcı adları"))];
        for (k, e) in s.entries.iter().enumerate() {
            let on = k == sel;
            let group = e.sid.starts_with("S-1-5-32-") || e.sid == "S-1-1-0" || e.sid == "S-1-5-11" || e.sid.starts_with("S-1-15-");
            list.push(
                rf_ui::a11y::option(h_flex().id(("ace", k)), e.name.clone(), on)
                    .gap_2()
                    .px_2()
                    .py(px(5.))
                    .rounded(px(4.))
                    .items_center()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.hover))
                    .hover(|d| d.bg(p.hover))
                    .child(Icon::new(if group { L::Users } else { L::User }).size(icon::SM).text_color(p.text_secondary))
                    .child(div().flex_1().min_w_0().truncate().child(e.name.clone()))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.sec_sel = k;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        out.push(card(p, list));
        if let Some(e) = s.entries.get(sel) {
            let allow = rf_win::security::ticks(e.allow, is_dir);
            let deny = rf_win::security::ticks(e.deny, is_dir);
            let mark = |on: bool| {
                div()
                    .w(px(70.))
                    .flex()
                    .justify_center()
                    .children(on.then(|| Icon::new(L::Check).size(icon::SM).text_color(p.accent)))
            };
            let mut rows = vec![
                h_flex()
                    .py(px(5.))
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(div().flex_1().min_w_0().truncate().child(format!("{} {}", e.name, t!("için izinler"))))
                    .child(div().w(px(70.)).flex().justify_center().child(t!("İzin ver")))
                    .child(div().w(px(70.)).flex().justify_center().child(t!("Reddet")))
                    .into_any_element(),
            ];
            for r in RIGHTS {
                if r == Right::List && !is_dir {
                    continue;
                }
                let label = match r {
                    Right::Full => t!("Tam denetim"),
                    Right::Modify => t!("Değiştirme"),
                    Right::ReadExecute => t!("Okuma ve yürütme"),
                    Right::List => t!("Klasör içeriğini listeleme"),
                    Right::Read => t!("Okuma"),
                    Right::Write => t!("Yazma"),
                    Right::Special => t!("Özel izinler"),
                };
                rows.push(
                    h_flex()
                        .py(px(5.))
                        .text_sm()
                        .items_center()
                        .child(div().flex_1().child(label))
                        .child(mark(allow.contains(&r)))
                        .child(mark(deny.contains(&r)))
                        .into_any_element(),
                );
            }
            out.push(card(p, rows));
        }
        if s.protected {
            out.push(note(p, t!("Bu öğe izinlerini üst klasörden devralmıyor.")));
        }
        out.push(note(p, t!("İzinleri değiştirmek için Windows'un Güvenlik penceresini kullanın (yönetici izni isteyebilir).")));
        out.push(self.win_props_link(p, cx));
        out
    }

    fn win_props_link(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        link_button(p, "win-props2", L::ExternalLink, t!("Windows özellikleri…")).when(no_windows_properties(self.in_archive()), |d| d.hidden()).on_click(cx.listener(|v, _, _, _| v.windows_properties())).into_any_element()
    }

    fn render_details(&self, p: &Palette) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(inputs) = &self.desc_inputs {
            let field = |label: &'static str, input: &Entity<InputState>| {
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .py(px(4.))
                    .text_sm()
                    .child(div().w(px(150.)).flex_shrink_0().text_color(p.text_secondary).child(label))
                    .child(text_field(p, input))
                    .into_any_element()
            };
            out.push(card(
                p,
                vec![
                    section(p, t!("Açıklama")),
                    field(t!("Başlık"), &inputs[0]),
                    field(t!("Konu"), &inputs[1]),
                    field(t!("Etiketler"), &inputs[2]),
                    field(t!("Yorumlar"), &inputs[3]),
                    field(t!("Yazarlar"), &inputs[4]),
                    note(p, t!("Dosyanın içine yazılır; birden çok etiket ya da yazar noktalı virgülle ayrılır.")),
                ],
            ));
        }
        if let Some(pe) = &self.pe {
            let mut rows = vec![section(p, t!("Program"))];
            let mut add = |k: &'static str, v: &Option<String>| {
                if let Some(v) = v.as_ref().filter(|v| !v.trim().is_empty()) {
                    rows.push(row(p, k, v.clone()));
                }
            };
            add(t!("Dosya açıklaması"), &pe.description);
            add(t!("Dosya sürümü"), &pe.version);
            add(t!("Ürün adı"), &pe.product);
            add(t!("Ürün sürümü"), &pe.product_version);
            add(t!("Şirket"), &pe.company);
            add(t!("Telif hakkı"), &pe.copyright);
            add(t!("Ticari markalar"), &pe.trademarks);
            add(t!("Dil"), &pe.language);
            add(t!("Özgün dosya adı"), &pe.original_filename);
            add(t!("İç ad"), &pe.internal_name);
            rows.push(row(p, t!("Mimari"), pe.arch.to_string()));
            out.push(card(p, rows));
        }
        if !self.media.is_empty() {
            let mut rows = vec![section(p, t!("İçerik"))];
            rows.extend(self.media.iter().map(|(k, v)| row(p, crate::i18n::t(k), v.clone())));
            out.push(card(p, rows));
        }
        if let (Some(path), Some(Ok(i))) = (self.single(), &self.info) {
            let mut letters = String::new();
            for (bit, c) in [(READONLY, 'R'), (HIDDEN, 'H'), (0x4, 'S'), (ARCHIVE, 'A'), (COMPRESSED, 'C'), (ENCRYPTED, 'E'), (0x400, 'L'), (0x1000, 'O')] {
                if i.attrs & bit != 0 {
                    letters.push(c);
                }
            }
            let mut rows = vec![
                section(p, t!("Dosya")),
                row(p, t!("Ad"), file_name(path)),
                row(p, t!("Klasör yolu"), path.parent().map(|d| breakable(&d.to_string_lossy())).unwrap_or_default()),
            ];
            // (a creation time the file system does not keep is left out, as on the General tab)
            if i.created_ms != 0 {
                rows.push(row(p, t!("Oluşturulma"), format::datetime_full(i.created_ms)));
            }
            rows.extend([
                row(p, t!("Değiştirilme"), format::datetime_full(i.modified_ms)),
                row(p, t!("Boyut"), format::size(i.size)),
                row(p, t!("Öznitelikler"), if letters.is_empty() { "—".into() } else { letters }),
            ]);
            if let Some(Ok(s)) = &self.security {
                if let Some(o) = &s.owner {
                    rows.push(row(p, t!("Sahip"), o.clone()));
                }
            }
            if let Ok(pc) = std::env::var("COMPUTERNAME") {
                rows.push(row(p, t!("Bilgisayar"), format!("{pc} ({})", t!("bu bilgisayar"))));
            }
            out.push(card(p, rows));
        }
        if !self.streams.is_empty() {
            let mut rows = vec![section(p, t!("Veri akışları"))];
            rows.extend(self.streams.iter().map(|(name, size)| row_dyn(p, name.clone(), format::size(*size))));
            rows.push(note(p, t!("Dosyanın içeriğinin yanında tutulan adlandırılmış akışlar (NTFS). İndirilen dosyalardaki Zone.Identifier bunlardan biridir.")));
            out.push(card(p, rows));
        }
        out
    }

    fn render_signatures(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(s) = &self.signatures else { return vec![] };
        let mut out = Vec::new();
        let (ok_icon, color, text) = match &s.verdict {
            Ok(()) => (L::ShieldCheck, hsla(140. / 360., 0.6, 0.45, 1.), t!("Bu dijital imza geçerli.").to_string()),
            Err(e) => (L::ShieldAlert, p.danger, format!("{} ({})", t!("Bu dijital imza geçerli değil."), verdict_reason(e))),
        };
        out.push(
            h_flex()
                .gap_2()
                .px_4()
                .py_3()
                .rounded(theme::RADIUS)
                .bg(p.card_bg)
                .border_1()
                .border_color(p.border)
                .items_center()
                .text_sm()
                .child(Icon::new(ok_icon).size(icon::XL).text_color(color))
                .child(div().flex_1().child(text))
                .into_any_element(),
        );
        let sel = self.sig_sel.min(s.list.len().saturating_sub(1));
        let mut list = vec![
            h_flex()
                .py(px(5.))
                .text_xs()
                .text_color(p.text_secondary)
                .child(div().flex_1().child(t!("İmzalayan")))
                .child(div().w(px(70.)).child(t!("Özet")))
                .child(div().w(px(130.)).child(t!("Zaman damgası")))
                .into_any_element(),
        ];
        for (k, g) in s.list.iter().enumerate() {
            let on = k == sel;
            list.push(
                rf_ui::a11y::option(h_flex().id(("sig", k)), g.signer.clone(), on)
                    .px_1()
                    .py(px(5.))
                    .rounded(px(4.))
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.bg(p.hover))
                    .hover(|d| d.bg(p.hover))
                    .child(div().flex_1().min_w_0().truncate().child(g.signer.clone()))
                    .child(div().w(px(70.)).child(g.digest.clone()))
                    .child(div().w(px(130.)).child(g.timestamp_ms.map(format::datetime_full).unwrap_or_else(|| t!("Yok").to_string())))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.sig_sel = k;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        out.push(card(p, list));
        if let Some(g) = s.list.get(sel) {
            out.push(card(
                p,
                vec![
                    section(p, t!("İmza ayrıntıları")),
                    row(p, t!("İmzalayan"), g.signer.clone()),
                    row(p, t!("Veren"), g.issuer.clone()),
                    row(p, t!("Özet algoritması"), g.digest.clone()),
                    row(p, t!("İmzalanma zamanı"), g.timestamp_ms.map(format::datetime_full).unwrap_or_else(|| t!("Zaman damgası yok").to_string())),
                ],
            ));
        }
        out
    }

    fn render_sharing(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = vec![section(p, t!("Ağ dosya ve klasör paylaşımı"))];
        match &self.share {
            Some(s) => {
                rows.push(row(p, t!("Durum"), t!("Paylaşılıyor").to_string()));
                rows.push(row(p, t!("Ağ yolu"), s.clone()));
            }
            None => rows.push(row(p, t!("Durum"), t!("Paylaşılmıyor").to_string())),
        }
        vec![
            card(p, rows),
            note(p, t!("Paylaşımı açmak ya da değiştirmek yönetici izni gerektirir; Windows'un Paylaşım penceresinden yapılır.")),
            self.win_props_link(p, cx),
        ]
    }

    fn render_customize(&self, p: &Palette, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let current = match &self.folder_icon {
            Some((f, i)) => format!("{}, {i}", file_name(Path::new(f))),
            None => t!("Varsayılan").to_string(),
        };
        let start = self.folder_icon.clone().unwrap_or_else(|| (r"%SystemRoot%\System32\shell32.dll".to_string(), 3));
        let custom = self.folder_icon.is_some();
        let mut cards = vec![
            card(
                p,
                vec![
                    section(p, t!("Klasör simgesi")),
                    row(p, t!("Simge"), current),
                    h_flex()
                        .gap_4()
                        .py_1()
                        .child(link_button(p, "dir-icon", L::Palette, t!("Simge değiştir…")).on_click(cx.listener(move |v, _, window, cx| v.pick_icon(start.clone(), IconTarget::Folder, window, cx))))
                        .when(custom, |d| {
                            d.child(link_button(p, "dir-icon-reset", L::RotateCcw, t!("Varsayılana geri yükle")).on_click(cx.listener(|v, _, _, cx| {
                                v.folder_icon = None;
                                cx.notify();
                            })))
                        })
                        .into_any_element(),
                ],
            ),
            note(p, t!("Simge, klasöre bir desktop.ini dosyası yazılarak ayarlanır; Dosya Gezgini de aynı simgeyi gösterir.")),
        ];
        if let Some(tags_input) = &self.folder_tags_input {
            cards.push(card(
                p,
                vec![
                    section(p, t!("Etiketler")),
                    h_flex()
                        .gap_3()
                        .py_1()
                        .items_center()
                        .text_sm()
                        .child(div().w(px(150.)).flex_shrink_0().text_color(p.text_secondary).child(t!("Etiketler")))
                        .child(text_field(p, tags_input))
                        .into_any_element(),
                ],
            ));
            cards.push(note(p, t!("Etiketler, noktalı virgülle ayrılarak desktop.ini dosyasına yazılır; Dosya Gezgini de aynı etiketleri gösterir.")));
        }
        cards
    }
}

/// Everything the window shows about one item, read on a background thread.
fn load_one(p: &Path) -> Loaded {
    let mut l = Loaded::default();
    // an item inside an archive has no file of its own: what the archive says about it (size, dates), nothing read from the disk
    // (issue 1271: an error in a zip, an empty window in a 7z)
    if let Some((archive, inner)) = crate::archive_view::split_inside(p) {
        l.info = Some(archive_item_info(&archive, &inner));
        return l;
    }
    let info = rf_win::fileinfo::info(p).map_err(|e| e.to_string());
    let is_dir = info.as_ref().is_ok_and(|i| i.is_dir);
    let is_file = info.as_ref().is_ok_and(|i| !i.is_dir);
    l.blocked = is_file && rf_win::fileinfo::zone_blocked(p);
    l.streams = rf_win::fileinfo::streams(p);
    if is_file {
        l.desc = rf_win::props::editable(p);
    }
    l.caps = rf_win::fileinfo::volume_caps(p);
    if is_dir && is_root(p) {
        let letter = p.to_string_lossy().chars().next().unwrap_or('C').to_ascii_uppercase();
        l.drive = rf_win::drives::list_drives().into_iter().find(|d| d.letter.to_ascii_uppercase() == letter);
    }
    if is_dir {
        l.share = rf_win::fileinfo::share_of(p);
        if l.drive.is_none() {
            l.folder_icon = rf_win::folder_custom::folder_icon(p);
            l.folder_tags = rf_win::folder_custom::folder_tags(p);
        }
    }
    if is_file {
        if is_pe(p) {
            l.pe = rf_win::pe::info(p);
        }
        if signable(p) {
            l.signatures = rf_win::signature::read(p);
        }
        if ext_of(p) == "url" {
            l.web_shortcut = Some(rf_win::internet_shortcut::read(p));
        }
        if ext_of(p) == "lnk" {
            l.link = rf_win::shortcut::details(p).ok();
        }
        // the program the Compatibility tab is about
        let exe = match &l.link {
            Some(d) => Some(PathBuf::from(rf_win::localized::expand_env(&d.target))),
            None => Some(p.to_path_buf()),
        };
        l.compat_exe = exe.filter(|e| ext_of(e) == "exe");
        if let Some(e) = &l.compat_exe {
            l.compat = rf_win::compat::read(e);
            l.compat_all_users = rf_win::compat::read_all_users(e);
        }
    }
    l.info = Some(info);
    l
}

/// The Properties of `inner` in `archive`, from the archive's own listing of the folder that holds it.
fn archive_item_info(archive: &Path, inner: &Path) -> Result<Info, String> {
    let parent = inner.parent().unwrap_or(Path::new(""));
    let name = inner.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let entries = crate::archive_view::list_inside(archive, parent).map_err(|e| e.to_string())?;
    let e = entries.into_iter().find(|e| *e.name == *name).ok_or_else(|| t!("Arşivde bulunamadı").to_string())?;
    Ok(Info {
        is_dir: e.is_dir(),
        size: e.size,
        size_on_disk: None,
        created_ms: e.created_ms,
        modified_ms: e.modified_ms,
        accessed_ms: 0,
        attrs: 0,
        opens_with: None,
        type_name: None,
    })
}

/// WinVerifyTrust's reason (English, from rf_win::signature) in the UI language.
fn verdict_reason(e: &str) -> String {
    let l = e.to_ascii_lowercase();
    let k = if l.contains("does not match") {
        t!("imza dosyayla uyuşmuyor")
    } else if l.contains("distrust") {
        t!("sertifika açıkça engellenmiş")
    } else if l.contains("not trusted") {
        t!("sertifikaya güvenilmiyor")
    } else if l.contains("expired") {
        t!("sertifikanın süresi dolmuş")
    } else if l.contains("chain") {
        t!("sertifika zinciri kurulamadı")
    } else if l.contains("no signature") {
        t!("imza yok")
    } else if l.contains("revoked") {
        t!("sertifika iptal edilmiş")
    } else if l.contains("code signing") {
        t!("sertifika kod imzalamak için geçerli değil")
    } else {
        return e.to_string();
    };
    k.to_string()
}

/// A folder and everything under it (not following junctions or links), for a change that
/// goes down the tree.
fn walk(dir: &Path, cancel: &AtomicBool) -> Vec<PathBuf> {
    let mut out = vec![dir.to_path_buf()];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let p = e.path();
            if ft.is_dir() {
                // a junction is a directory with a reparse point
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if e.metadata().is_ok_and(|m| m.file_attributes() & 0x400 != 0) {
                        continue;
                    }
                }
                stack.push(p.clone());
            }
            out.push(p);
        }
    }
    out
}

/// The Security page of a file on Linux: its owner, its group and its permission bits as `ls -l` writes them. Windows' page of
/// permission lists has nothing to show there (a Linux file has no such list), so the page was the owner and an empty list.
#[cfg(target_os = "linux")]
fn posix_security(p: &Palette, path: &std::path::Path, s: &rf_win::security::Security) -> Vec<AnyElement> {
    vec![card(
        p,
        vec![
            row(p, t!("Nesne adı"), breakable(&path.to_string_lossy())),
            row(p, t!("Sahip"), s.owner.clone().unwrap_or_else(|| "—".into())),
            row(p, t!("Grup"), s.group.clone().unwrap_or_else(|| "—".into())),
            row(p, t!("İzinler"), rf_win::security::format_mode(s.mode)),
        ],
    )]
}

fn row(p: &Palette, k: &'static str, v: String) -> AnyElement {
    let group = SharedString::from(format!("prop-row-{k}-{v}"));
    h_flex()
        .group(group.clone())
        .w_full()
        .gap_3()
        .items_start()
        .py(px(7.))
        .text_sm()
        .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(k))
        .child(value_cell(p, group, v))
        .into_any_element()
}

/// A row's value with a copy button beside it, shown while the pointer is on the row: the window's texts cannot be selected, and
/// Explorer's can (a request on Discord, 2026-11-23).
fn value_cell(p: &Palette, group: SharedString, v: String) -> AnyElement {
    let copy = v.clone();
    let id = ElementId::Name(SharedString::from(format!("{group}-copy")));
    h_flex()
        .flex_1()
        .min_w_0()
        .gap_2()
        .items_start()
        .child(div().flex_1().min_w_0().child(v))
        .when(!copy.trim().is_empty(), |d| {
            d.child(
                rf_ui::a11y::button(div().id(id), t!("Kopyala"))
                    .flex_shrink_0()
                    .p(px(3.))
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .text_color(p.text_secondary)
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .hover(|s| s.bg(p.hover))
                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kopyala"), cx))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(unbreakable(&copy))))
                    .child(Icon::new(L::Copy).size(px(13.))),
            )
        })
        .into_any_element()
}

/// [`row`] with a name that is data (a stream's name), not one of our texts.
fn row_dyn(p: &Palette, k: String, v: String) -> AnyElement {
    let group = SharedString::from(format!("prop-row-{k}-{v}"));
    h_flex()
        .group(group.clone())
        .w_full()
        .gap_3()
        .items_start()
        .py(px(7.))
        .text_sm()
        .child(div().w(px(130.)).flex_shrink_0().overflow_hidden().text_ellipsis().text_color(p.text_secondary).child(k))
        .child(value_cell(p, group, v))
        .into_any_element()
}

/// A row with a small action on its right ("Change…").
fn row_with(p: &Palette, k: &'static str, v: String, action: AnyElement) -> AnyElement {
    h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .py(px(5.))
        .text_sm()
        .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(k))
        .child(div().flex_1().min_w_0().child(v))
        .child(action)
        .into_any_element()
}

/// A row whose value is a text box.
fn field_row(p: &Palette, k: &'static str, input: &Entity<InputState>) -> AnyElement {
    h_flex()
        .w_full()
        .gap_3()
        .items_center()
        .py(px(4.))
        .text_sm()
        .child(div().w(px(130.)).flex_shrink_0().text_color(p.text_secondary).child(k))
        .child(text_field(p, input))
        .into_any_element()
}

fn section(p: &Palette, title: &'static str) -> AnyElement {
    div().pt_1().pb(px(2.)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(title).into_any_element()
}

/// Leave a gap between a long file name and the window buttons.
fn title_bar_content_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = if cfg!(target_os = "macos") {
        caption::TRAFFIC_LIGHTS + space::XS.to_pixels(rem)
    } else {
        caption::START + caption::BUTTON * 3.
    };
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

fn note(p: &Palette, text: &str) -> AnyElement {
    div().text_xs().text_color(p.text_secondary).child(text.to_string()).into_any_element()
}

/// One program of the menu of "Change..." (Linux): picking it makes it the default for the file's type, and the row shows its name.
#[cfg(target_os = "linux")]
fn default_app_row(app: &rf_win::openwith::App, current: bool, ext: &str, view: WeakEntity<PropsView>, cx: &mut App) -> crate::fluent_menu::Item {
    use crate::fluent_menu::{self, Item, MenuIcon};
    // (set by the program's identity, never by its name: two programs can share one, issue 3725)
    let (id, name, ext) = (app.id.clone(), app.name.clone(), ext.to_string());
    let picture = app.icon.as_ref().map(|i| fluent_menu::shell_menu_icon(i, cx)).unwrap_or(MenuIcon::Lucide(L::AppWindow));
    Item::action(app.name.clone(), picture, move |_, cx| {
        if let Err(e) = rf_win::openwith::set_default(&ext, &id) {
            log::warn!("default program {id:?} for .{ext}: {e:#}");
            return;
        }
        let name = name.clone();
        let _ = view.update(cx, |v, cx| {
            if let Some(Ok(i)) = &mut v.info {
                i.opens_with = Some(name);
            }
            cx.notify();
        });
    })
    .checked(current)
}

fn link_button(p: &Palette, id: &'static str, icon: L, label: &'static str) -> Stateful<Div> {
    rf_ui::a11y::link(h_flex().id(id), label)
        .gap_1p5()
        .items_center()
        .flex_shrink_0()
        .text_sm()
        .text_color(p.accent)
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .child(Icon::new(icon).size(icon::SM))
        .child(label)
}

fn text_field(_p: &Palette, input: &Entity<InputState>) -> AnyElement {
    div().flex_1().min_w_0().child(crate::text_menu::input(input)).into_any_element()
}

fn card(p: &Palette, rows: Vec<AnyElement>) -> AnyElement {
    let mut children = Vec::with_capacity(rows.len() * 2);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            children.push(div().w_full().h(px(1.)).bg(p.divider).into_any_element());
        }
        children.push(r);
    }
    v_flex()
        .w_full()
        .px_4()
        .py_1()
        .rounded(theme::RADIUS)
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .children(children)
        .into_any_element()
}

fn check_row(
    p: &Palette,
    id: &'static str,
    label: &'static str,
    on: Option<bool>,
    click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let (fill, mark) = match on {
        Some(true) => (Some(p.accent), Some(L::Check)),
        None => (Some(p.accent), Some(L::Minus)),
        Some(false) => (None, None),
    };
    rf_ui::a11y::checkbox(h_flex().id(id), label, on == Some(true))
        .gap_3()
        .py(px(7.))
        .items_center()
        .text_sm()
        .cursor_pointer()
        .child(
            div()
                .size(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .when_some(fill, |d, c| d.bg(c))
                .when(fill.is_none(), |d| d.border_1().border_color(p.text_secondary))
                .children(mark.map(|m| Icon::new(m).size(icon::XS).text_color(p.accent_text))),
        )
        .child(div().flex_1().min_w_0().child(label))
        .on_click(click)
        .into_any_element()
}

impl Render for PropsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        // over HyperGlass the cards take the light wash the Settings cards have, as the window's own ground does: the opaque card
        // colour covered the glass, so only the title bar and the gaps between the cards showed it (the user, 2026-12-20)
        if crate::glass::shown(Self::hwnd(window)) {
            p.card_bg = p.hover;
        }
        self.hotkey.sync(window);
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            let h = Self::hwnd(window);
            if h != 0 {
                rf_win::window::set_dark_mode(h, p.dark);
            }
        }
        let acrylic = crate::theme::properties_acrylic();
        if self.acrylic_seen != acrylic {
            self.acrylic_seen = acrylic;
            window.set_background_appearance(crate::theme::properties_material());
        }
        // (follows the setting both ways: glass when it is Glass, its Mica back when it is not or the engine gives up)
        self.glass.sync(crate::theme::window_glass(), p.dark, crate::theme::properties_material(), window, cx, |v: &mut PropsView| &mut v.glass);
        let title = match (self.single(), &self.drive) {
            (_, Some(d)) => format!("{} — {}", crate::places::drive_name(d), t!("Özellikler")),
            (Some(path), None) => format!("{} — {}", file_name(path), t!("Özellikler")),
            (None, None) => format!("{} — {}", crate::i18n::items(self.paths.len()), t!("Özellikler")),
        };
        window.set_window_title(&title);

        // header: big icon / thumbnail + name
        let icon: AnyElement = match (self.entry(), &self.drive) {
            (_, Some(_)) => Icon::new(L::HardDrive).size(px(40.)).text_color(p.text_secondary).into_any_element(),
            (Some(e), None) => {
                let dir = self.paths[0].parent().map(Path::to_path_buf).unwrap_or_default();
                let pic = if e.is_dir() {
                    self.images.update(cx, |c, cx| c.icon_sized(&dir, &e, 96, cx))
                } else {
                    self.images.update(cx, |c, cx| c.thumbnail(&dir, &e, 96, cx))
                };
                match pic {
                    Some(im) => img(im).size(px(48.)).object_fit(ObjectFit::Contain).into_any_element(),
                    None => {
                        let cat = crate::icons::category(&e);
                        Icon::new(crate::icons::icon_for(cat)).size(px(40.)).text_color(theme::kind_color(cat, p.dark)).into_any_element()
                    }
                }
            }
            (None, None) => Icon::new(if self.paths.len() > 1 { L::Files } else { L::File }).size(px(40.)).text_color(p.text_secondary).into_any_element(),
        };
        let name: AnyElement = match (&self.name, &self.drive) {
            (_, Some(d)) => div().flex_1().min_w_0().text_base().font_weight(FontWeight::SEMIBOLD).child(crate::places::drive_name(d)).into_any_element(),
            (Some(n), None) => text_field(&p, n),
            (None, None) => div().flex_1().min_w_0().text_base().font_weight(FontWeight::SEMIBOLD).child(crate::i18n::items(self.paths.len())).into_any_element(),
        };

        // tabs (they wrap onto a second row when many, as Windows' do)
        let pages = self.pages();
        if let Some(start) = self.start_page.filter(|s| pages.iter().any(|(pg, _)| pg == s)) {
            self.page = start;
            self.start_page = None;
        }
        if !pages.iter().any(|(pg, _)| *pg == self.page) {
            self.page = Page::General;
        }
        let show_tabs = pages.len() > 1;
        let tab_btn = |pg: Page, label: &'static str| {
            let on = pg == self.page;
            rf_ui::a11y::tab(div().id(label), label, on)
                .flex_1()
                .h(px(32.))
                .px_2()
                .whitespace_nowrap()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .border_b_2()
                .when(on, |d| d.border_color(p.accent).text_color(p.text).font_weight(FontWeight::SEMIBOLD))
                .when(!on, |d| d.border_color(gpui::transparent_black()).text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
                .child(label)
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.page = pg;
                    match pg {
                        Page::Hashes if v.hash.is_none() => {
                            let path = v.paths[0].clone();
                            v.hash = Some(cx.new(|cx| crate::hash_panel::HashPanel::new(path, cx)));
                        }
                        Page::Security | Page::Details => v.load_security(cx),
                        _ => {}
                    }
                    cx.notify();
                }))
        };
        let split_rows = pages.len() > 5 && f32::from(window.viewport_size().width) < 600.;
        let tabs = if split_rows {
            let mid = pages.len().div_ceil(2);
            let (top, bottom) = pages.split_at(mid);
            v_flex()
                .w_full()
                .child(h_flex().w_full().gap_1().border_b_1().border_color(p.divider).children(top.iter().map(|&(pg, l)| tab_btn(pg, l))))
                .child(h_flex().w_full().gap_1().border_b_1().border_color(p.divider).children(bottom.iter().map(|&(pg, l)| tab_btn(pg, l))))
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .gap_1()
                .border_b_1()
                .border_color(p.divider)
                .children(pages.iter().map(|&(pg, l)| tab_btn(pg, l)))
                .into_any_element()
        };

        let body: Vec<AnyElement> = match self.page {
            Page::General => self.render_general(&p, cx),
            Page::Shortcut => self.render_shortcut(&p, cx),
            Page::WebShortcut => self.render_web_shortcut(&p, cx),
            Page::Compat => self.render_compat(&p, cx),
            Page::Security => self.render_security(&p, cx),
            Page::Details => self.render_details(&p),
            Page::Signatures => self.render_signatures(&p, cx),
            Page::Sharing => self.render_sharing(&p, cx),
            Page::Customize => self.render_customize(&p, cx),
            Page::Hashes => self.hash.clone().map(|h| vec![card(&p, vec![div().py_2().child(h).into_any_element()])]).unwrap_or_default(),
        };

        let button = |id: &'static str, label: &'static str, primary: bool| {
            rf_ui::a11y::button(div().id(id), label)
                .min_w(px(88.))
                .h(px(32.))
                .px_4()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .cursor_pointer()
                .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).border_2().border_color(transparent_black()))
                .when(!primary, |d| d.bg(p.hover).border_1().border_color(p.border))
                .when(primary, |d| d.hover(|s| p.dialog_primary_hover(s)).active(|s| s.bg(p.dialog_colored_button(p.accent, true))))
                .when(!primary, |d| d.hover(|s| s.bg(p.dialog_button_hover())).active(|s| s.bg(p.dialog_button_pressed())))
                .child(label)
        };
        let dirty = self.dirty(cx);
        let bar_w = title_bar_content_width(window.viewport_size().width, window.rem_size());

        v_flex()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "escape" => window.remove_window(),
                "enter" => v.apply(true, window, cx),
                _ => {}
            }))
            .child(
                p.title_bar(theme::TITLEBAR_H, typography::CAPTION.apply(
                    h_flex()
                        .w(bar_w)
                        .min_w_0()
                        .overflow_hidden()
                        .gap(space::SM)
                        .child(Icon::new(L::Info).size(icon::SM))
                        .child(div().flex_1().min_w_0().truncate().child(title.clone())),
                )),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_5()
                    .pt_2()
                    .pb_3()
                    .gap_3()
                    .child(h_flex().gap_3().items_center().child(div().size(px(48.)).flex_shrink_0().flex().items_center().justify_center().child(icon)).child(name))
                    .when(show_tabs, |d| d.child(tabs)),
            )
            .child(
                v_flex()
                    .id("props-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_5()
                    .pb_4()
                    .gap_4()
                    .children(body),
            )
            .child(
                h_flex()
                    .px_5()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(div().flex_1().min_w_0().text_xs().text_color(p.danger).children(self.error.clone()))
                    .child(button("ok", t!("Tamam"), true).on_click(cx.listener(|v, _, window, cx| v.apply(true, window, cx))))
                    .child(button("cancel", t!("İptal"), false).on_click(|_, window, _| window.remove_window()))
                    .child(
                        button("apply", t!("Uygula"), false)
                            .when(!dirty, |d| d.opacity(0.5))
                            .on_click(cx.listener(|v, _, window, cx| v.apply(false, window, cx))),
                    ),
            )
            // (the menu of "Change..." is drawn inside the window on Linux, by the window that opened it)
            .children(crate::fluent_menu::current(window, cx))
    }
}

/// What the name box should say instead of `typed`, if anything. A name that was not changed stays, also one `tidy_name` would write
/// otherwise: OK must not rename the item. With nothing left of it ("???") it stays too, and the message says what is wrong.
fn tidied_name(old: &str, typed: &str) -> Option<String> {
    let trimmed = typed.trim();
    if typed == old || trimmed == old {
        return None;
    }
    let name = rf_core::rename::tidy_name(trimmed);
    (!name.is_empty() && name != trimmed).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::{
        ARCHIVE, AtomicBool, Lock, NOT_INDEXED, Path, READONLY, admin_box, admin_click, attrs_from, breakable, date_text, date_typed, is_pe, is_root,
        merge_attrs, signable, title_bar_content_width, unbreakable, walk,
    };

    #[test]
    fn a_date_reads_back_as_it_was_typed_and_nonsense_is_no_date() {
        let ms = |text: &str| date_typed(text).map(|t| chrono::DateTime::<chrono::Utc>::from(t).timestamp_millis());
        for text in ["2026-12-31 14:30:05", "1965-07-02 08:00:00"] {
            assert_eq!(date_text(ms(text).unwrap()), text);
        }
        assert_eq!(date_text(ms(" 2026-12-31 14:30 ").unwrap()), "2026-12-31 14:30:00");
        assert_eq!(date_text(0), "", "a date that is not kept");
        for text in ["", "2026-12-31", "31.12.2026 14:30", "2026-02-30 10:00", "2026-12-31 25:00", "1500-01-01 00:00", "26-01-01 00:00", "tomorrow"] {
            assert_eq!(date_typed(text), None, "{text}");
        }
    }

    #[test]
    fn a_copied_location_keeps_the_text_a_terminal_can_open() {
        // (issue 1879: the row's copy button handed cmd the zero width spaces that let the path wrap)
        let dir = r"C:\Users\Ornek\Music";
        assert!(breakable(dir).contains('\u{200B}'));
        assert_eq!(unbreakable(&breakable(dir)), dir);
        // a row that was never made breakable is copied as it reads, and a name's own zero width space is not mistaken for one
        assert_eq!(unbreakable("3,53 MB (3.699.550 bayt)"), "3,53 MB (3.699.550 bayt)");
        assert_eq!(unbreakable(&breakable("a\u{200B}b.txt")), "a\u{200B}b.txt");
        assert_eq!(unbreakable(r"C:\a\ b"), r"C:\a\ b");
    }

    #[test]
    fn a_name_with_characters_windows_does_not_allow_is_tidied_in_the_box() {
        let tidied = |typed: &str| super::tidied_name("a.txt", typed);
        assert_eq!(tidied("Notes: Q4?.txt").as_deref(), Some("Notes - Q4.txt"));
        assert_eq!(tidied("a?.txt").as_deref(), Some("a.txt"), "the old name again: nothing is renamed");
        assert_eq!(tidied("b.txt"), None, "a good name stays as it is");
        assert_eq!(tidied("???"), None, "nothing would be left: the box keeps it and the message says why");
        for old in ["doc2   .docx", " doc2   .docx"] {
            assert_eq!(super::tidied_name(old, old), None, "a name that was not changed is not tidied");
        }
    }

    #[test]
    fn a_rename_may_change_only_the_case_and_never_replaces_another_item() {
        let dir = std::env::temp_dir().join(format!("rf-props-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let names = || std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
        std::fs::write(dir.join("ÖZET.txt"), "one").unwrap();
        // "ÖZET" to "özet" was refused as a name another item has: only the case of A to Z was looked at
        for (from, to) in [("ÖZET.txt", "özet.txt"), ("özet.txt", "Özet.TXT")] {
            assert!(!super::name_taken(&dir.join(from), &dir.join(to)), "{from} to {to}");
            super::rename_item(&dir.join(from), &dir.join(to)).unwrap();
            assert_eq!(names(), [to]);
        }
        std::fs::write(dir.join("b.txt"), "two").unwrap();
        assert!(super::name_taken(&dir.join("b.txt"), &dir.join("Özet.TXT")));
        assert_eq!(super::rename_item(&dir.join("b.txt"), &dir.join("Özet.TXT")).unwrap_err(), crate::t!("Bu adla bir öğe zaten var"));
        // where the case makes two names (most Linux disks), "B.txt" is another file and was replaced without a word
        std::fs::write(dir.join("B.txt"), "three").unwrap();
        if names().len() == 3 {
            assert!(super::rename_item(&dir.join("b.txt"), &dir.join("B.txt")).is_err());
            assert_eq!(std::fs::read_to_string(dir.join("B.txt")).unwrap(), "three");
        }
        assert_eq!(std::fs::read_to_string(dir.join("Özet.TXT")).unwrap(), "one");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_file_count_is_grouped_as_the_byte_count_is() {
        // issue 5811: a Chinese window said "19.535" files under a size of "21,225,050,675" bytes
        use crate::i18n::{Lang, set};
        let shown = [Lang::from_code("zh-Hans"), Lang::En, Lang::Tr].map(|lang| {
            set(lang);
            (super::group(19_535), crate::preview::size_and_bytes(19_535))
        });
        // (Turkish last: rf-core's words for sizes are one value for all the tests, and they expect Turkish)
        assert_eq!(shown.each_ref().map(|(count, _)| count.as_str()), ["19,535", "19,535", "19.535"]);
        for (count, size) in &shown {
            assert!(size.contains(&format!("({count} ")), "{count} beside {size}");
        }
    }

    #[test]
    fn a_shared_file_lets_only_its_compatibility_settings_save() {
        // issue 2073: the shortcut sits on the shared desktop and the Compatibility settings live with this user alone
        assert!(Lock::Shared.allows(true, false));
        assert!(!Lock::Shared.allows(true, true));
        assert!(!Lock::Shared.allows(false, true));
        assert!(!Lock::ReadOnly.allows(true, false));
        assert!(Lock::Open.allows(true, true));
    }

    #[test]
    fn the_admin_box_shows_every_setting_that_starts_a_shortcut_elevated() {
        // issue 3880: the shortcut's own flag and the target program's compatibility setting both start it as administrator
        assert_eq!(admin_box(false, false, false), Some(false));
        assert_eq!(admin_box(true, false, false), Some(true));
        assert_eq!(admin_box(false, true, false), Some(true));
        assert_eq!(admin_box(true, true, false), Some(true));
        assert_eq!(admin_box(false, false, true), None, "only the all-users setting, which RustyFiles reads and does not write");
        assert_eq!(admin_box(false, true, true), Some(true));
        // unticking it clears both places that start the shortcut elevated; ticking it sets the shortcut's own flag only
        assert_eq!(admin_click(true, false), (false, false));
        assert_eq!(admin_click(false, true), (false, false));
        assert_eq!(admin_click(true, true), (false, false));
        assert_eq!(admin_click(false, false), (true, false));
    }

    #[test]
    fn title_bar_content_leaves_room_for_window_controls() {
        use gpui::px;
        assert_eq!(title_bar_content_width(px(500.), px(16.)), px(370.));
        assert_eq!(title_bar_content_width(px(420.), px(16.)), px(290.));
        assert_eq!(title_bar_content_width(px(150.), px(16.)), px(80.));
        assert_eq!(title_bar_content_width(px(500.), px(20.)), px(366.));
    }

    #[test]
    fn attribute_tristates_merge() {
        let mut acc = [None; 7];
        merge_attrs(&mut acc, READONLY | ARCHIVE, true);
        merge_attrs(&mut acc, ARCHIVE | NOT_INDEXED, false);
        // read-only mixed, hidden off, archive on, indexed mixed
        assert_eq!(&acc[..4], &[None, Some(false), Some(true), None]);
        let mut a = attrs_from(acc);
        assert!(!a.changed());
        a.readonly.toggle();
        assert!(a.changed());
        a.commit();
        assert!(!a.changed());
    }

    #[test]
    fn system_attribute_is_independent_and_tracks_mixed_selections() {
        let mut acc = [None; 7];
        merge_attrs(&mut acc, super::SYSTEM, true);
        merge_attrs(&mut acc, super::SYSTEM | super::HIDDEN, false);
        assert_eq!(acc[6], Some(true));
        assert_eq!(acc[1], None);
        let mut a = attrs_from(acc);
        a.system.toggle();
        assert!(a.changed());
        assert!(!a.hidden.changed());
        a.commit();
        assert!(!a.changed());
        merge_attrs(&mut acc, 0, false);
        assert_eq!(acc[6], None);
    }

    #[test]
    fn kinds_of_files() {
        assert!(is_pe(Path::new(r"C:\a\b.EXE")) && is_pe(Path::new("x.dll")) && !is_pe(Path::new("x.txt")));
        assert!(signable(Path::new("kur.msi")) && signable(Path::new("a.ps1")) && !signable(Path::new("a.png")));
        assert!(is_root(Path::new(r"C:\")) && !is_root(Path::new(r"C:\Windows")));
    }

    #[test]
    fn walking_a_tree() {
        let d = std::env::temp_dir().join(format!("rf-props-walk-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/x.txt"), b"x").unwrap();
        std::fs::write(d.join("y.txt"), b"y").unwrap();
        let all = walk(&d, &AtomicBool::new(false));
        assert_eq!(all.len(), 5, "{all:?}");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
