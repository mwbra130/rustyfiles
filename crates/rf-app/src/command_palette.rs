//! Command palette (Ctrl+Shift+P / F1): fuzzy-filter every command and the folders visited before (`folder_history`, unless
//! `palette_folder_history` is off), or type a path to jump. Opened by Ctrl+P (`SearchFolderHistory`) it lists past folders only;
//! opened by Ctrl+Shift+A (`SearchTabs`) the window's open tabs and the ones closed recently (issue 79, as FilePilot's tab search).

use std::path::PathBuf;

use rf_ui::input::{InputEvent, InputState};
use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::actions::*;
use crate::theme::{self, Palette};

struct Cmd {
    label: &'static str,
    /// The label in lower case, made once: every keystroke scores it ([`score_lowered`]).
    lower: String,
    /// The label as written here, in Turkish: what its English is looked up by ([`english_name`]).
    source: &'static str,
    keys: &'static str,
    icon: L,
    action: fn() -> Box<dyn Action>,
}

impl Cmd {
    // Settings still needs the built-in shortcut to restore it. Show the current one only in the palette (issue 6326).
    fn shown_keys(&self, bindings: &crate::settings::keybindings::Keybindings) -> SharedString {
        match bindings.keys_of((self.action)().name()) {
            Some(keys) if crate::keymap_editor::is_cleared(keys) => SharedString::default(),
            Some(keys) => crate::keymap_editor::pretty(keys).into(),
            None => self.keys.into(),
        }
    }
}

macro_rules! cmd {
    ($label:expr, $keys:expr, $icon:expr, $act:expr) => {
        Cmd { label: crate::i18n::t($label), lower: crate::i18n::t($label).to_lowercase(), source: $label, keys: $keys, icon: $icon, action: || Box::new($act) }
    };
}

/// The commands the palette offers: the two terminal ones only where a terminal can start (`ctx_menu::can_open_terminal`).
fn offered(mut cmds: Vec<Cmd>, terminal: bool) -> Vec<Cmd> {
    if !terminal {
        let ours = [crate::i18n::t("Terminalde aç"), crate::i18n::t("Terminalde yönetici olarak aç")];
        cmds.retain(|c| !ours.contains(&c.label));
    }
    // (Linux has no administrator terminal to open: see `ctx_menu::with_admin_terminal`)
    if cfg!(target_os = "linux") {
        let admin = crate::i18n::t("Terminalde yönetici olarak aç");
        cmds.retain(|c| c.label != admin);
    }
    cmds
}

fn commands() -> Vec<Cmd> {
    vec![
        cmd!("Yeni sekme", "Ctrl+T", L::Plus, NewTab),
        cmd!("Yeni pencere", "Ctrl+N", L::AppWindow, NewWindow),
        cmd!("Sekmeyi kapat", "Ctrl+W", L::X, CloseTab),
        // (in the list so that Settings › Keyboard shortcuts shows them and they can be given other keys: issue 1066)
        cmd!("Sonraki sekme", "Ctrl+Tab", L::ChevronRight, NextTab),
        cmd!("Önceki sekme", "Ctrl+Shift+Tab", L::ChevronLeft, PrevTab),
        // (no key of their own: whoever wants them on Ctrl+Tab gives them the keys in Settings, issue 5967)
        cmd!("Son kullanım sırasına göre sonraki sekme", "", L::ChevronRight, NextRecentTab),
        cmd!("Son kullanım sırasına göre önceki sekme", "", L::ChevronLeft, PrevRecentTab),
        cmd!("Sekmeyi çoğalt", "Ctrl+Shift+K", L::Copy, DuplicateTab),
        cmd!("Sekmeyi yeniden adlandır", "", L::Pencil, RenameTab),
        cmd!("Sekmeyi sabitle veya sabitlemeyi kaldır", "", L::Pin, ToggleTabPin),
        cmd!("Sekmeyi yeni pencereye taşı", "", L::AppWindow, MoveTabToNewWindow),
        cmd!("Yinelenen sekmeleri kapat", "", L::X, CloseDuplicateTabs),
        cmd!("Diğer sekmeleri kapat", "", L::X, CloseOtherTabs),
        cmd!("Tüm sekmeleri kapat", "", L::X, CloseAllTabs),
        // (no key of their own: in the list so that Settings › Keyboard shortcuts can give them one, issue 3950)
        cmd!("Sağdaki sekmeleri kapat", "", L::X, CloseTabsToRight),
        cmd!("Soldaki sekmeleri kapat", "", L::X, CloseTabsToLeft),
        cmd!("Kapatılan sekmeyi yeniden aç", "Ctrl+Shift+T", L::RotateCcw, ReopenClosedTab),
        cmd!("Yeni klasör", "Ctrl+Shift+N", L::FolderPlus, NewFolder),
        cmd!("Yeni metin belgesi", "", L::FilePlus, NewTextFile),
        cmd!("Bağlantıdan indir…", "", L::Download, DownloadFromLink),
        cmd!("Yenile", "F5", L::RotateCw, Refresh),
        cmd!("Ağ sürücüsüne bağlan…", "", L::Network, MapNetworkDrive),
        cmd!("rustyfiles'ı yeniden başlat", "Ctrl+Alt+Shift+R", L::RotateCw, RestartApp),
        cmd!("Oturumu kaydet…", "", L::Save, SaveSession),
        cmd!("Ağ sürücüsü bağlantısını kes…", "", L::Network, DisconnectNetworkDrive),
        cmd!("Geri", "Alt+←", L::ArrowLeft, GoBack),
        cmd!("İleri", "Alt+→", L::ArrowRight, GoForward),
        cmd!("Üst klasör", "Alt+↑", L::ArrowUp, GoUp),
        cmd!("Ana sayfa", "Alt+Home", L::House, GoHome),
        cmd!("Ayarlar", "Ctrl+,", L::Settings, GoSettings),
        cmd!("Geri dönüşüm kutusu", "", L::Trash, GoRecycleBin),
        cmd!("Adres çubuğuna git", "Ctrl+L", L::TextCursorInput, FocusAddress),
        cmd!("Ara", "Ctrl+F", L::Search, FocusSearch),
        cmd!("Bu klasörü filtrele", "Ctrl+Shift+F", L::ListFilter, ToggleFilter),
        cmd!("Gizli öğeleri göster/gizle", "Ctrl+H", L::Eye, ToggleHidden),
        // The View menu's switches can be given keys in Settings (issue 8033).
        cmd!("Dosya uzantıları", "", L::FileType, ToggleFileExtensions),
        cmd!("Küçük resimler", "", L::Image, ToggleThumbnails),
        cmd!("Detay görünümü", "Ctrl+Shift+1", L::List, ViewDetails),
        cmd!("Izgara görünümü", "Ctrl+Shift+2", L::LayoutGrid, ViewGrid),
        cmd!("Sütun görünümü", "Ctrl+Shift+3", L::Columns3, ViewColumns),
        cmd!("Kart görünümü", "Ctrl+Shift+4", L::LayoutList, ViewCards),
        cmd!("Liste görünümü", "Ctrl+Shift+5", L::TextAlignJustify, ViewList),
        cmd!("Fotoğraf görünümü", "Ctrl+Shift+6", L::Images, ViewPhotos),
        cmd!("Simgeleri büyüt", "Ctrl+=", L::ZoomIn, ZoomIn),
        cmd!("Rafa ekle", "Ctrl+Shift+S", L::Inbox, AddToShelf),
        cmd!("Rafı göster/gizle", "", L::Inbox, ToggleShelf),
        cmd!("Yer imleri çubuğunu göster/gizle", "", L::Bookmark, ToggleBookmarksBar),
        cmd!("Tam ekran", "F11", L::Maximize, ToggleFullscreen),
        cmd!("Her zaman üstte", "", L::Pin, ToggleAlwaysOnTop),
        cmd!("Kompakt görünüm", "", L::PictureInPicture2, ToggleCompactOverlay),
        cmd!("Tek tıklama ile açmayı değiştir", "", L::MousePointer, ToggleSingleClick),
        cmd!("Klasör takma adına git", "@", L::AtSign, GoToFolderAlias),
        cmd!("Geçmiş klasörlerde ara", "Ctrl+P", L::Clock, SearchFolderHistory),
        cmd!("Sekmelerde ara", "Ctrl+Shift+A", L::PanelTop, SearchTabs),
        cmd!("Quick jump", "Ctrl+G", L::FolderOpen, QuickJump),
        cmd!("Sağa döndür", "", L::RotateCwSquare, RotateRight),
        cmd!("Sola döndür", "", L::RotateCcwSquare, RotateLeft),
        cmd!("Simgeleri küçült", "Ctrl+-", L::ZoomOut, ZoomOut),
        cmd!("Ada göre sırala, A'dan Z'ye", "", L::ArrowUpDown, SortNameAToZ),
        cmd!("Ada göre sırala, Z'den A'ya", "", L::ArrowUpDown, SortNameZToA),
        cmd!("Değiştirme tarihine göre sırala, en yeni önce", "", L::ArrowUpDown, SortModifiedNewestFirst),
        cmd!("Değiştirme tarihine göre sırala, en eski önce", "", L::ArrowUpDown, SortModifiedOldestFirst),
        cmd!("Oluşturma tarihine göre sırala, en yeni önce", "", L::ArrowUpDown, SortCreatedNewestFirst),
        cmd!("Oluşturma tarihine göre sırala, en eski önce", "", L::ArrowUpDown, SortCreatedOldestFirst),
        cmd!("Türe göre sırala, A'dan Z'ye", "", L::ArrowUpDown, SortTypeAToZ),
        cmd!("Türe göre sırala, Z'den A'ya", "", L::ArrowUpDown, SortTypeZToA),
        cmd!("Boyuta göre sırala, en büyük önce", "", L::ArrowUpDown, SortSizeLargestFirst),
        cmd!("Boyuta göre sırala, en küçük önce", "", L::ArrowUpDown, SortSizeSmallestFirst),
        cmd!("Çift panel aç/kapat", "Ctrl+Shift+D", L::Columns2, ToggleDualPane),
        cmd!("Panel değiştir", "F6", L::ArrowLeftRight, SwitchPane),
        cmd!("Panelleri karşılaştır", "Shift+F2", L::GitCompareArrows, ComparePanes),
        cmd!("Sol panelin sürücüsünü seç", "Alt+F1", L::HardDrive, DrivePickerLeft),
        cmd!("Sağ panelin sürücüsünü seç", "Alt+F2", L::HardDrive, DrivePickerRight),
        cmd!("Panellerin içeriklerini de karşılaştır", "", L::FileDiff, CompareContents),
        cmd!("Alt klasörleri de karşılaştır aç/kapat", "", L::FolderTree, CompareSubfolders),
        cmd!("Farklı olanları seç", "", L::ListChecks, SelectCompareDifferences),
        cmd!("Bölmeyi yan yana böl", "", L::Columns2, SplitPaneSideBySide),
        cmd!("Bölmeyi üst üste böl", "", L::Rows2, SplitPaneStacked),
        cmd!("Etkin bölmeyi kapat", "Ctrl+Shift+W", L::X, CloseActivePane),
        cmd!("Klasörü diğer panelde göster", "", L::Columns2, ShowInOtherPane),
        cmd!("Seçili klasörü diğer panelde aç", "", L::Columns2, OpenSelectedInOtherPane),
        cmd!("Önizleme paneli", "Alt+P", L::PanelRight, TogglePreview),
        cmd!("Kenar çubuğu", "Ctrl+B", L::PanelLeft, ToggleSidebar),
        cmd!("Terminalde aç", "Ctrl+Shift+`", L::SquareTerminal, OpenTerminal),
        cmd!("Terminalde yönetici olarak aç", "", L::ShieldCheck, OpenTerminalAdmin),
        cmd!("Düzenleyicide aç", "", L::Code, OpenInIde),
        cmd!("Metin düzenleyicide düzenle", "F4", L::FilePen, EditFiles),
        cmd!("Klasörü düzenle", "", L::WandSparkles, OrganizeFolder),
        cmd!("Açık / koyu tema", "Ctrl+Alt+T", L::SunMoon, ToggleTheme),
        cmd!("Yeni pencerede aç", "Ctrl+Alt+Enter", L::AppWindow, OpenInNewWindow),
        cmd!("Yeni sekmede aç", "Shift+Enter", L::SquarePlus, OpenSelectedInNewTab),
        cmd!("Tümünü seç", "Ctrl+A", L::SquareCheck, SelectAll),
        cmd!("Aynı türdekileri seç", "", L::Files, SelectSameType),
        cmd!("Aynı karakterle başlayanları seç", "", L::CaseSensitive, SelectSameStart),
        cmd!("Seçimi tersine çevir", "", L::ArrowLeftRight, InvertSelection),
        cmd!("Tüm grupları daralt / genişlet", "Ctrl+Shift+G", L::ChevronsDownUp, ToggleAllGroups),
        cmd!("Öğeyi seç/bırak", "Ctrl+Space", L::SquareCheck, ToggleSelection),
        cmd!("Seçili klasörlerin boyutunu hesapla", "Ctrl+K", L::Ruler, CalculateFolderSizes),
        cmd!("Kopyala", "Ctrl+C", L::Copy, CopyItems),
        cmd!("Kes", "Ctrl+X", L::Scissors, CutItems),
        cmd!("Yapıştır", "Ctrl+V", L::ClipboardPaste, PasteItems),
        cmd!("Seçili klasöre yapıştır", "Ctrl+Shift+V", L::ClipboardPaste, PasteIntoSelected),
        cmd!("Kısayol olarak yapıştır", "", L::Link, PasteShortcut),
        cmd!("Geri dönüşüm kutusuna taşı", "Del", L::Trash, DeleteItems),
        cmd!("Kalıcı olarak sil", "Shift+Del", L::TrashOff, DeletePermanently),
        cmd!("Yeniden adlandır", "F2", L::Pencil, RenameItem),
        cmd!("Çoğalt", "Ctrl+Alt+D", L::CopyPlus, DuplicateItems),
        cmd!("Diğer panele kopyala", "Shift+F5", L::CopyPlus, CopyToOtherPane),
        cmd!("Diğer panele taşı", "Shift+F6", L::MoveRight, MoveToOtherPane),
        cmd!("Geri al", "Ctrl+Z", L::Undo2, Undo),
        cmd!("Yolu kopyala", "Ctrl+Shift+C", L::Link, CopyPath),
        cmd!("Adı kopyala", "", L::ClipboardCopy, CopyName),
        cmd!("Adı uzantısız kopyala", "", L::TextCursorInput, CopyNameWithoutExtension),
        cmd!("Birlikte aç…", "", L::AppWindow, OpenWith),
        cmd!("Özellikler", "Alt+Enter", L::Info, Properties),
        cmd!("Sağ tık menüsü", "Shift+F10", L::Menu, ShowContextMenu),
    ]
}

// Settings also lists actions that do not belong in the palette itself, such as opening it (issue 6322).
fn shortcut_commands() -> impl Iterator<Item = Cmd> {
    commands().into_iter().chain([
        cmd!("Komut paleti", "F1", L::Command, ToggleCommandPalette),
        cmd!("DirectLook'ta aç", "Ctrl+Enter", L::Eye, OpenInDirectLook),
        cmd!("Yinele", "Ctrl+Y", L::Redo2, Redo),
        cmd!("Tırnak içinde kopyala", "Ctrl+Alt+C", L::ClipboardCopy, CopyPathQuoted),
        cmd!("Araç çubuğu", "Ctrl+Shift+B", L::PanelTop, ToggleToolbar),
    ])
}

/// Every command for the shortcut editor: (label, default keys, action short name).
pub fn shortcut_entries() -> Vec<(&'static str, &'static str, String)> {
    shortcut_commands()
        .map(|c| {
            let name = (c.action)().name().rsplit("::").next().unwrap_or_default().to_string();
            (c.label, c.keys, name)
        })
        .collect()
}

/// A command's English name, by its action's short name. (not `i18n::english_of` its label: in German "Aktualisieren" is both Refresh
/// and Update, and that one gives either)
pub fn english_name(action: &str) -> &'static str {
    static NAMES: std::sync::LazyLock<std::collections::HashMap<String, &'static str>> = std::sync::LazyLock::new(|| {
        let english: std::collections::HashMap<_, _> = rf_i18n::i18n_en::EN.iter().copied().collect();
        shortcut_commands()
            .map(|c| ((c.action)().name().rsplit("::").next().unwrap_or_default().to_string(), english.get(c.source).copied().unwrap_or("")))
            .collect()
    });
    NAMES.get(action).copied().unwrap_or("")
}

pub enum PaletteEvent {
    Dismiss,
    Run(Box<dyn Action>),
    Navigate(PathBuf),
    /// A tab of the tab search: an open one to switch to, or a closed one to open again (`TabEntry::id`).
    Tab { closed: bool, id: usize },
}

/// One tab the tab search lists.
#[derive(Clone, Debug, PartialEq)]
pub struct TabEntry {
    pub label: String,
    /// The tab's place, written out (its path), matched as well.
    pub detail: String,
    pub closed: bool,
    /// The open tab's index in the window, or the closed one's in the window's list of closed tabs.
    pub id: usize,
}

impl EventEmitter<PaletteEvent> for CommandPalette {}

/// What the palette lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaletteMode {
    /// Commands, and past folders once something is typed (when the setting allows).
    Commands { with_folders: bool },
    /// Past folders only (Ctrl+P).
    Folders,
    /// The window's tabs, open and recently closed (Ctrl+Shift+A).
    Tabs,
}

/// One row under the typed path's row.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    /// An index into `cmds`.
    Cmd(usize),
    Folder(PathBuf),
    /// An index into `tabs`.
    Tab(usize),
}

/// How many rows are listed under the typed path's row. The tab search lists every tab and shows this many at a time, the rest
/// by scrolling (issue 79: "it can only display a maximum of 12 tabs ... add a scrollbar").
const VISIBLE: usize = 12;
/// A row's height and the gap between two rows.
const ROW_H: f32 = 34.;
const ROW_GAP: f32 = 2.;
/// At most this many past folders among the commands (the folder-only mode lists [`VISIBLE`]).
const FOLDERS_AMONG_COMMANDS: usize = 5;

pub struct CommandPalette {
    input: Entity<InputState>,
    mode: PaletteMode,
    cmds: Vec<Cmd>,
    folders: Vec<crate::folder_history::Visit>,
    /// Each folder's name and path in lower case, beside `folders`, made once when the palette opens.
    folder_lower: Vec<(String, String)>,
    tabs: Vec<TabEntry>,
    /// Each tab's label and path in lower case, beside `tabs`, made once when the palette opens.
    tab_lower: Vec<(String, String)>,
    /// What matches the query, best first (plus an optional path row at the top).
    filtered: Vec<Row>,
    path: Option<PathBuf>,
    selected: usize,
    /// The list's scroll place (the tab search's list can be longer than what shows).
    scroll: ScrollHandle,
    _sub: Subscription,
}

/// How many of the matching rows a mode lists: every tab, [`VISIBLE`] of anything else.
fn listed(mode: PaletteMode, matching: usize) -> usize {
    if mode == PaletteMode::Tabs { matching } else { matching.min(VISIBLE) }
}

/// How well `label` matches the lowercase query `q`: a substring (earlier is better), else its letters in order (fewer gaps is
/// better); `None` when it does not match.
pub(crate) fn score(label: &str, q: &str) -> Option<i32> {
    if q.is_empty() {
        return Some(0);
    }
    score_lowered(&label.to_lowercase(), q)
}

/// [`score`] for a label that is already in lower case: the palette makes those once when it
/// opens, instead of lowercasing every label again on every keystroke.
pub(crate) fn score_lowered(l: &str, q: &str) -> Option<i32> {
    if q.is_empty() {
        return Some(0);
    }
    if let Some(i) = l.find(q) {
        return Some(100 - i as i32);
    }
    // subsequence match ("ykl" → "yeni klasör")
    let mut it = l.chars();
    let mut gaps = 0;
    for qc in q.chars() {
        let mut found = false;
        for c in it.by_ref() {
            if c == qc {
                found = true;
                break;
            }
            gaps += 1;
        }
        if !found {
            return None;
        }
    }
    Some(50 - gaps)
}

fn as_path(q: &str) -> Option<PathBuf> {
    let t = q.trim().trim_matches('"');
    let looks = t.len() >= 2 && (t.as_bytes()[1] == b':' || t.starts_with("\\\\") || t.starts_with('%')) || crate::quick_jump::is_unix_path(t);
    looks.then(|| PathBuf::from(t))
}

/// The rows matching `query`, best first. Commands: every one while nothing is typed; past folders join them once something is
/// typed (at most [`FOLDERS_AMONG_COMMANDS`], a command first when both match as well). Folder mode: past folders only.
/// The tabs matching `q` (lower case), best first; every tab, open ones first, while nothing is typed.
/// How well a tab with this name and path matches the lowercase query `q`: the name counts a little more than the path. Words
/// separated by spaces each have to match the name or the path, in any order (discussion 1101: "llo rld tyf" found nothing, the
/// spaces were part of the one piece looked for).
/// `label` and `detail` are already in lower case (see [`score_lowered`]).
fn tab_score(label: &str, detail: &str, q: &str) -> Option<i32> {
    let one = |w: &str| score_lowered(label, w).map(|s| s + 10).into_iter().chain(score_lowered(detail, w)).max();
    if !q.contains(char::is_whitespace) {
        return one(q);
    }
    q.split_whitespace().map(one).sum::<Option<i32>>()
}

fn filter_tabs(tabs: &[TabEntry], lower: &[(String, String)], q: &str) -> Vec<Row> {
    let mut by: Vec<(i32, usize)> = tabs
        .iter()
        .zip(lower)
        .enumerate()
        .filter_map(|(i, (t, (label, detail)))| {
            let s = tab_score(label, detail, q)?;
            Some((s - if t.closed { 1 } else { 0 }, i))
        })
        .collect();
    by.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    by.into_iter().map(|(_, i)| Row::Tab(i)).collect()
}

fn filter(mode: PaletteMode, cmds: &[Cmd], folders: &[crate::folder_history::Visit], folder_lower: &[(String, String)], query: &str) -> Vec<Row> {
    let q = query.trim().to_lowercase();
    let cmds = if matches!(mode, PaletteMode::Folders | PaletteMode::Tabs) { &[][..] } else { cmds };
    let mut by_cmd: Vec<(i32, usize)> = cmds.iter().enumerate().filter_map(|(i, c)| score_lowered(&c.lower, &q).map(|s| (s, i))).collect();
    by_cmd.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let by_folder: Vec<(i32, PathBuf)> = match mode {
        PaletteMode::Commands { with_folders: true } if !q.is_empty() => {
            crate::folder_history::rank(folders, folder_lower, &q).into_iter().take(FOLDERS_AMONG_COMMANDS).map(|(s, v)| (s, v.path.clone())).collect()
        }
        PaletteMode::Commands { .. } => Vec::new(),
        PaletteMode::Folders => crate::folder_history::rank(folders, folder_lower, &q).into_iter().map(|(s, v)| (s, v.path.clone())).collect(),
        PaletteMode::Tabs => Vec::new(),
    };
    // both lists are best first: merge them by how well they match
    let mut out = Vec::with_capacity(by_cmd.len() + by_folder.len());
    let (mut c, mut f) = (by_cmd.into_iter().peekable(), by_folder.into_iter().peekable());
    loop {
        let take_cmd = match (c.peek(), f.peek()) {
            (Some(a), Some(b)) => a.0 >= b.0,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_cmd {
            out.extend(c.next().map(|(_, i)| Row::Cmd(i)));
        } else {
            out.extend(f.next().map(|(_, p)| Row::Folder(p)));
        }
    }
    out
}

impl CommandPalette {
    /// `folders`: the remembered folders, most recent first (`folder_history::snapshot`); unused when the mode lists none.
    pub fn new(mode: PaletteMode, folders: Vec<crate::folder_history::Visit>, tabs: Vec<TabEntry>, terminal: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = match mode {
            PaletteMode::Commands { .. } => crate::t!("Komut ara veya yol yaz…"),
            PaletteMode::Folders => crate::t!("Geçmiş klasörlerde ara…"),
            PaletteMode::Tabs => crate::t!("Sekmelerde ara…"),
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => this.refilter(cx),
            InputEvent::PressEnter { .. } => this.run_selected(cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let cmds = if matches!(mode, PaletteMode::Folders | PaletteMode::Tabs) { Vec::new() } else { offered(commands(), terminal) };
        let folder_lower = crate::folder_history::lowered(&folders);
        let tab_lower = tabs.iter().map(|t| (t.label.to_lowercase(), t.detail.to_lowercase())).collect();
        let mut this = Self { input, mode, cmds, folders, folder_lower, tabs, tab_lower, filtered: Vec::new(), path: None, selected: 0, scroll: ScrollHandle::new(), _sub: sub };
        this.refilter(cx);
        this
    }

    /// Whether the keyboard is in the palette's box.
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.input.read(cx).focus_handle(cx).is_focused(window)
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        // (the tab search takes no typed path)
        self.path = as_path(&raw).filter(|_| self.mode != PaletteMode::Tabs).map(|_| PathBuf::from(raw.trim().trim_matches('"')));
        self.filtered = if self.mode == PaletteMode::Tabs { filter_tabs(&self.tabs, &self.tab_lower, &raw.trim().to_lowercase()) } else { filter(self.mode, &self.cmds, &self.folders, &self.folder_lower, &raw) };
        self.selected = 0;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    /// Leaves out past folders that turned out not to be there any more, while the list is open.
    pub fn leave_out(&mut self, gone: &[PathBuf], cx: &mut Context<Self>) {
        let before = self.folders.len();
        let keep: Vec<bool> = self.folders.iter().map(|v| !gone.contains(&v.path)).collect();
        let mut k = keep.iter();
        self.folders.retain(|_| *k.next().unwrap_or(&true));
        let mut k = keep.iter();
        self.folder_lower.retain(|_| *k.next().unwrap_or(&true));
        if self.folders.len() != before {
            let selected = self.selected;
            self.refilter(cx);
            self.selected = selected.min(self.rows().saturating_sub(1));
        }
    }

    /// The rows drawn (and walked by Up/Down): the path row and the listed others (`listed`).
    fn rows(&self) -> usize {
        listed(self.mode, self.filtered.len()) + usize::from(self.path.is_some())
    }

    fn run_selected(&mut self, cx: &mut Context<Self>) {
        let mut ix = self.selected;
        if let Some(p) = &self.path {
            if ix == 0 {
                cx.emit(PaletteEvent::Navigate(p.clone()));
                return;
            }
            ix -= 1;
        }
        match self.filtered.get(ix) {
            Some(Row::Cmd(ci)) => cx.emit(PaletteEvent::Run((self.cmds[*ci].action)())),
            Some(Row::Folder(p)) => cx.emit(PaletteEvent::Navigate(p.clone())),
            Some(Row::Tab(ti)) => {
                let t = &self.tabs[*ti];
                cx.emit(PaletteEvent::Tab { closed: t.closed, id: t.id })
            }
            None => {}
        }
    }

    fn row(&self, ix: usize, icon: L, label: String, keys: SharedString, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let sel = ix == self.selected;
        rf_ui::a11y::option(h_flex().id(("pal", ix)), label.clone(), sel)
            .h(px(ROW_H))
            .flex_shrink_0()
            .px_3()
            .gap_3()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .when(sel, |d| d.bg(p.selection))
            .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
            .child(Icon::new(icon).size(icon::MD).text_color(if sel { p.accent } else { p.text_secondary }))
            .child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
            // (a folder's full path here can be long: it gives way first)
            .when(!keys.is_empty(), |d| {
                d.child(
                    div()
                        .max_w(px(320.))
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_xs()
                        .text_color(p.text_tertiary)
                        .child(keys),
                )
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = ix;
                this.run_selected(cx);
            }))
            .into_any_element()
    }
}

impl Render for CommandPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        // (as high as `VISIBLE` rows at most: a longer list scrolls, and the row the keyboard is on is kept in view)
        let mut list = v_flex()
            .id("palette-list")
            .gap(px(ROW_GAP))
            .max_h(px(VISIBLE as f32 * ROW_H + (VISIBLE - 1) as f32 * ROW_GAP))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let mut ix = 0;
        if let Some(path) = self.path.clone() {
            list = list.child(self.row(ix, L::FolderOpen, format!("{} {}", crate::t!("Git:"), path.display()), "Enter".into(), &p, cx));
            ix += 1;
        }
        let visible: Vec<Row> = self.filtered.iter().take(listed(self.mode, self.filtered.len())).cloned().collect();
        let scrolls = visible.len() > VISIBLE;
        for r in visible {
            let (icon, label, keys): (L, String, SharedString) = match r {
                Row::Cmd(ci) => {
                    let c = &self.cmds[ci];
                    (c.icon, c.label.to_string(), c.shown_keys(&cx.global::<crate::settings::Settings>().keybindings))
                }
                Row::Folder(path) => (
                    L::Folder,
                    rf_core::history::display_name(&path),
                    path.to_string_lossy().into_owned().into(),
                ),
                // (a closed tab says so before its place)
                Row::Tab(ti) => {
                    let t = &self.tabs[ti];
                    let detail = if t.closed { format!("{} · {}", crate::t!("Kapatıldı"), t.detail) } else { t.detail.clone() };
                    (if t.closed { L::RotateCcw } else { L::PanelTop }, t.label.clone(), detail.into())
                }
            };
            list = list.child(self.row(ix, icon, label, keys, &p, cx));
            ix += 1;
        }
        let card_w = palette_width(f32::from(window.viewport_size().width));
        // scrim + card
        div()
            .id("palette-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(hsla(0., 0., 0., 0.25))
            // (the wheel over the palette is the palette's: at the end of its list it went on to the folder behind)
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaletteEvent::Dismiss)))
            .child(
                v_flex()
                    .id("palette")
                    .absolute()
                    .top(px(72.))
                    .left(relative(0.5))
                    .ml(px(-card_w / 2.))
                    .w(px(card_w))
                    .p_2()
                    .gap_2()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        let n = this.rows();
                        match ev.keystroke.key.as_str() {
                            "down" if n > 0 => {
                                this.selected = (this.selected + 1) % n;
                                this.scroll.scroll_to_item(this.selected);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "up" if n > 0 => {
                                this.selected = (this.selected + n - 1) % n;
                                this.scroll.scroll_to_item(this.selected);
                                cx.stop_propagation();
                                cx.notify();
                            }
                            "escape" => {
                                cx.stop_propagation();
                                cx.emit(PaletteEvent::Dismiss);
                            }
                            _ => {}
                        }
                    }))
                    .child(crate::text_menu::palette_input(&self.input, &p, if self.mode == PaletteMode::Folders { L::Clock } else { L::Command }))
                    .child(div().relative().child(list).when(scrolls, |d| {
                        d.child(Scrollbar::vertical("palette-scrollbar", &self.scroll, ScrollbarMode::Always))
                    }))
                    .when(self.rows() == 0, |d| {
                        let none = match self.mode {
                            PaletteMode::Commands { .. } => crate::t!("Eşleşen komut yok"),
                            PaletteMode::Folders if self.folders.is_empty() => crate::t!("Henüz gezilen klasör yok"),
                            PaletteMode::Folders => crate::t!("Eşleşen klasör yok"),
                            PaletteMode::Tabs => crate::t!("Eşleşen sekme yok"),
                        };
                        d.child(div().p_3().text_sm().text_color(p.text_secondary).child(none))
                    }),
            )
    }
}

const PALETTE_MAX_W: f32 = 580.;
const PALETTE_MIN_W: f32 = 220.;
const PALETTE_SIDE_MARGIN: f32 = 16.;

fn palette_width(viewport_w: f32) -> f32 {
    (viewport_w - 2. * PALETTE_SIDE_MARGIN).clamp(PALETTE_MIN_W, PALETTE_MAX_W)
}

#[cfg(test)]
mod tests {
    use super::{PALETTE_MAX_W, PALETTE_MIN_W, PaletteMode, Row, as_path, commands, filter, offered, palette_width, score, tab_score};

    #[test]
    fn palette_width_fits_narrow_windows_and_caps_at_default() {
        assert_eq!(palette_width(1200.), PALETTE_MAX_W);
        assert_eq!(palette_width(400.), 368.);
        assert_eq!(palette_width(320.), 288.);
        assert_eq!(palette_width(200.), PALETTE_MIN_W);
    }

    /// The tab search lists every tab that matches; commands and folders keep to what shows at once (issue 79).
    #[test]
    fn the_tab_search_lists_every_tab() {
        use super::{VISIBLE, listed};
        assert_eq!(listed(PaletteMode::Tabs, 40), 40);
        assert_eq!(listed(PaletteMode::Tabs, 3), 3);
        assert_eq!(listed(PaletteMode::Folders, 40), VISIBLE);
        assert_eq!(listed(PaletteMode::Commands { with_folders: true }, 40), VISIBLE);
    }

    #[test]
    fn the_tab_search_finds_a_tab_by_its_name_or_place_open_ones_first() {
        use super::{TabEntry, filter_tabs};
        let t = |label: &str, detail: &str, closed: bool, id: usize| TabEntry { label: label.into(), detail: detail.into(), closed, id };
        let tabs = vec![t("Downloads", "C:/Users/u/Downloads", false, 0), t("Projects", "D:/Work/Projects", false, 1), t("Downloads", "E:/Old/Downloads", true, 0)];
        let lower: Vec<(String, String)> = tabs.iter().map(|t| (t.label.to_lowercase(), t.detail.to_lowercase())).collect();
        assert_eq!(filter_tabs(&tabs, &lower, ""), vec![Row::Tab(0), Row::Tab(1), Row::Tab(2)], "all, open ones first");
        assert_eq!(filter_tabs(&tabs, &lower, "down"), vec![Row::Tab(0), Row::Tab(2)], "the open one before the closed one of the same name");
        assert_eq!(filter_tabs(&tabs, &lower, "work"), vec![Row::Tab(1)], "by its place too");
        assert!(filter_tabs(&tabs, &lower, "zzz").is_empty());
    }
    use crate::folder_history::Visit;
    use std::path::PathBuf;

    fn visits() -> Vec<Visit> {
        [r"D:\Projeler\rustyfiles", r"C:\Users\me\Downloads", r"C:\Windows"]
            .iter()
            .enumerate()
            .map(|(i, p)| Visit::new(PathBuf::from(p), 10 - i as i64, 1))
            .collect()
    }

    fn folders(rows: &[Row]) -> Vec<String> {
        rows.iter().filter_map(|r| if let Row::Folder(p) = r { Some(p.to_string_lossy().into_owned()) } else { None }).collect()
    }

    #[test]
    fn the_palette_shows_changed_shortcuts_and_hides_cleared_ones() {
        let cmds = commands();
        let find = |name: &str| cmds.iter().find(|c| (c.action)().name().rsplit("::").next() == Some(name)).unwrap();
        let refresh = find("Refresh");
        let close = find("CloseDuplicateTabs");
        let mut bindings = crate::settings::keybindings::Keybindings::default();
        assert_eq!(&*refresh.shown_keys(&bindings), "F5");
        assert!(close.shown_keys(&bindings).is_empty());
        bindings.record("f8", "Refresh");
        bindings.record("alt-shift-k", "rustyfiles::CloseDuplicateTabs");
        assert_eq!(&*refresh.shown_keys(&bindings), "F8");
        assert_eq!(&*close.shown_keys(&bindings), "Alt+Shift+K");
        bindings.record(&crate::keymap_editor::cleared_key("Refresh"), "Refresh");
        assert!(refresh.shown_keys(&bindings).is_empty());
        bindings.remove("Refresh");
        assert_eq!(&*refresh.shown_keys(&bindings), "F5");
    }

    #[test]
    fn tab_menu_commands_can_be_given_shortcuts_but_start_without_keys() {
        let palette = commands();
        let shortcuts = super::shortcut_entries();
        for name in ["RenameTab", "ToggleTabPin", "MoveTabToNewWindow", "CloseDuplicateTabs"] {
            let count = palette.iter().filter(|c| (c.action)().name().rsplit("::").next() == Some(name)).count();
            assert_eq!(count, 1, "{name} in the palette");
            let keys: Vec<_> = shortcuts.iter().filter(|row| row.2 == name).map(|row| row.1).collect();
            assert_eq!(keys, [""], "{name} in Keyboard shortcuts");
            assert!(!super::english_name(name).is_empty(), "{name} has an English search term");
        }
    }

    #[test]
    fn file_extensions_and_thumbnails_can_have_shortcuts_but_start_without_keys() {
        let palette = commands();
        let shortcuts = super::shortcut_entries();
        for (name, label) in [("ToggleFileExtensions", "File extensions"), ("ToggleThumbnails", "Thumbnails")] {
            let count = palette.iter().filter(|c| (c.action)().name().rsplit("::").next() == Some(name)).count();
            assert_eq!(count, 1, "{name} in the palette");
            let keys: Vec<_> = shortcuts.iter().filter(|row| row.2 == name).map(|row| row.1).collect();
            assert_eq!(keys, [""], "{name} in Keyboard shortcuts");
            assert_eq!(super::english_name(name), label);
        }
    }

    #[test]
    fn the_terminal_commands_are_offered_only_where_a_terminal_can_start() {
        let all = commands().len();
        // (on Linux the administrator one is never offered: there is no such terminal)
        assert_eq!(offered(commands(), true).len(), all - usize::from(cfg!(target_os = "linux")));
        let without = offered(commands(), false);
        assert_eq!(without.len(), all - 2);
        for key in ["Terminalde aç", "Terminalde yönetici olarak aç"] {
            assert!(without.iter().all(|c| c.label != crate::i18n::t(key)));
        }
    }

    #[test]
    fn folders_join_the_commands_only_once_typed_and_only_when_allowed() {
        let (cmds, v) = (commands(), visits());
        let on = PaletteMode::Commands { with_folders: true };
        assert!(folders(&filter(on, &cmds, &v, &crate::folder_history::lowered(&v), "")).is_empty(), "nothing typed: the commands as before");
        assert_eq!(folders(&filter(on, &cmds, &v, &crate::folder_history::lowered(&v), "downl")), [r"C:\Users\me\Downloads"]);
        assert!(folders(&filter(PaletteMode::Commands { with_folders: false }, &cmds, &v, &crate::folder_history::lowered(&v), "downl")).is_empty());
    }

    #[test]
    fn folder_mode_lists_past_folders_only_most_recent_first() {
        let (cmds, v) = (commands(), visits());
        let all = filter(PaletteMode::Folders, &cmds, &v, &crate::folder_history::lowered(&v), "");
        assert_eq!(folders(&all), [r"D:\Projeler\rustyfiles", r"C:\Users\me\Downloads", r"C:\Windows"]);
        assert_eq!(all.len(), 3, "no commands");
        assert_eq!(folders(&filter(PaletteMode::Folders, &cmds, &v, &crate::folder_history::lowered(&v), "rusty")), [r"D:\Projeler\rustyfiles"]);
    }

    /// Discussion 1101: words separated by spaces each have to match the tab's name or its path, in any order.
    #[test]
    fn a_tab_is_found_by_several_words_in_any_order() {
        let path = r"d:\rustyfiles\hello world";
        assert!(tab_score("hello world", path, "llo rld tyf").is_some());
        assert!(tab_score("hello world", path, "tyf llo").is_some(), "any order");
        assert!(tab_score("hello world", path, "llo xyz").is_none(), "every word must match");
        assert_eq!(tab_score("downloads", r"c:\users\me\downloads", "down"), Some(score("Downloads", "down").unwrap() + 10), "one word as before");
        // a label lowered once scores the same as one lowered inside score, Turkish included
        for label in ["Yeni Klasör", "İNDİRİLENLER", "Straße", "Σίσυφος"] {
            for q in ["klas", "i̇ndi̇ri̇lenler", "straße", "σίσυφος", "xyz"] {
                assert_eq!(super::score_lowered(&label.to_lowercase(), q), score(label, q), "{label} / {q}");
            }
        }
    }

    #[test]
    fn fuzzy() {
        assert!(score("Yeni klasör", "klas").unwrap() > score("Yeni klasör", "ykl").unwrap());
        assert!(score("Yeni klasör", "xyz").is_none());
        assert_eq!(as_path(r"C:\Windows"), Some(PathBuf::from(r"C:\Windows")));
        assert!(as_path("yeni").is_none());
        assert_eq!(as_path("~/Downloads").is_some(), cfg!(not(windows)));
    }
}
