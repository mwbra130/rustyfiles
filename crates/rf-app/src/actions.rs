use gpui::*;

gpui::actions!(
    rustyfiles,
    [
        GoBack,
        BackspaceBack,
        GoForward,
        LeaveTree,
        FocusNextPane,
        FocusPrevPane,
        DialogNext,
        DialogPrev,
        GoUp,
        GoHome,
        Refresh,
        OpenSelected,
        OpenInDirectLook,
        SelectNext,
        SelectPrev,
        SelectFirst,
        SelectLast,
        SelectAll,
        SelectSameType,
        SelectSameStart,
        CalculateFolderSizes,
        ExtendNext,
        ExtendPrev,
        ExtendFirst,
        ExtendLast,
        ExtendPageDown,
        ExtendPageUp,
        PageDown,
        PageUp,
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        /// The tabs in the order they were last used (issue 5967). No keys of their own: Ctrl+Tab keeps the order of the strip.
        NextRecentTab,
        PrevRecentTab,
        ReopenClosedTab,
        SelectTab1,
        SelectTab2,
        SelectTab3,
        SelectTab4,
        SelectTab5,
        SelectTab6,
        SelectTab7,
        SelectTab8,
        SelectTab9,
        FocusAddress,
        FocusSearch,
        ToggleHidden,
        ToggleFileExtensions,
        ToggleThumbnails,
        OpenTerminal,
        /// The selected files in the chosen text editor (Settings › Developer tools; Notepad when none), F4 as in Total Commander.
        EditFiles,
        Properties,
        ClearSelection,
        CopyItems,
        CutItems,
        PasteItems,
        PasteIntoSelected,
        PasteShortcut,
        DeleteItems,
        DeletePermanently,
        DuplicateItems,
        CopyToOtherPane,
        MoveToOtherPane,
        RenameItem,
        NewFolder,
        NewTextFile,
        DownloadFromLink,
        ShowContextMenu,
        CopyPath,
        CopyName,
        CopyNameWithoutExtension,
        OpenWith,
        SelectLeft,
        SelectRight,
        ExtendLeft,
        ExtendRight,
        ViewDetails,
        ViewGrid,
        TogglePreview,
        ToggleSidebar,
        ToggleDualPane,
        SwitchPane,
        /// The two panes' folders compared: what one lacks, what is newer, what differs (Shift+F2, as in Total Commander).
        ComparePanes,
        /// The list of drives for the left pane (Alt+F1, as in Total Commander; with one pane, for it).
        DrivePickerLeft,
        /// The list of drives for the right pane (Alt+F2, as in Total Commander; with one pane, for it).
        DrivePickerRight,
        /// The files of the same name, size and time in the two compared panes read and compared byte by byte.
        CompareContents,
        /// The subfolders of the two compared panes compared too, or no longer: a folder with something different inside is marked,
        /// and opening it in one pane opens it in the other.
        CompareSubfolders,
        /// The active pane of a compared tab selects what is worth copying to the other one (missing there, newer, or not the same).
        SelectCompareDifferences,
        ToggleCommandPalette,
        SearchFolderHistory,
        SearchTabs,
        QuickJump,
        GoSettings,
        GoRecycleBin,
        ViewColumns,
        ViewCards,
        ViewList,
        ViewPhotos,
        Undo,
        MapNetworkDrive,
        RestartApp,
        SaveSession,
        DisconnectNetworkDrive,
        NewWindow,
        ZoomIn,
        ZoomOut,
        AddToShelf,
        InvertSelection,
        ToggleSelection,
        ToggleShelf,
        ToggleBookmarksBar,
        ToggleFullscreen,
        ToggleAlwaysOnTop,
        ToggleCompactOverlay,
        ToggleSingleClick,
        GoToFolderAlias,
        RotateRight,
        RotateLeft,
        ToggleToolbar,
        Redo,
        DuplicateTab,
        RenameTab,
        ToggleTabPin,
        MoveTabToNewWindow,
        CloseDuplicateTabs,
        CloseOtherTabs,
        CopyPathQuoted,
        OpenInIde,
        ToggleTheme,
        CloseAllTabs,
        // (the two rows of a tab's menu as commands, so that a key can be given to them: issue 3950)
        CloseTabsToRight,
        CloseTabsToLeft,
        SplitPaneSideBySide,
        SplitPaneStacked,
        CloseActivePane,
        /// The folder of the pane in use in the other pane too (issue 2881).
        ShowInOtherPane,
        /// The selected folder (or browsable archive) in the other pane; a tab with one pane is split for it. It has no key until
        /// one is given to it in Settings › Shortcuts.
        OpenSelectedInOtherPane,
        OpenInNewWindow,
        /// The selected folder (or browsable archive) in a new tab, as the context menu's row does (issue 5113).
        OpenSelectedInNewTab,
        OpenTerminalAdmin,
        OrganizeFolder,
        ToggleAllGroups,
        OpenIconThemesFolder,
        SortNameAToZ,
        SortNameZToA,
        SortModifiedNewestFirst,
        SortModifiedOldestFirst,
        SortCreatedNewestFirst,
        SortCreatedOldestFirst,
        SortTypeAToZ,
        SortTypeZToA,
        SortSizeLargestFirst,
        SortSizeSmallestFirst,
        ToggleFilter,
    ]
);

pub const FOLDER_CTX: &str = "FolderView";
/// Where a key the user gives to "Select the same type" or "Select the same first character" works: not in a text field.
const SAME_TYPE_CTX: &str = "FolderView && !Input";
/// The folder tree's key context. Tab is bound in it (to [`LeaveTree`]) because rf-ui binds Tab at the window's
/// root to "focus the next tab stop": a binding is matched before any key listener is asked, so the tree's own key handler never
/// saw Tab, and the keyboard stayed in the tree (issue 38: "TAB seems to be buggy, mine is not going anywhere"). A binding in a
/// context nearer to the focus wins over the root's.
pub const TREE_CTX: &str = "FolderTree";
/// The question dialog's key context: Tab and Shift+Tab move between its buttons there (bound here for the same reason as the
/// tree's Tab: the root's Tab binding would take the key first).
pub const DIALOG_CTX: &str = "Dialog";
/// The Open / Save window's name box: Tab and Shift+Tab there (for the same reason).
pub const PICK_NAME_CTX: &str = "PickName";
/// A slider with the keyboard. Settings stands in the file list's place and so in its context, whose shortcuts have the arrows, Home, End
/// and Page Up / Down: a shortcut runs before any key listener is asked, so the slider's own never saw them and no key moved it.
pub const SLIDER_CTX: &str = "Slider";

/// The keys a slider takes (`settings_view::slider_key_in`), kept from the shortcuts around it.
fn slider_bindings() -> impl Iterator<Item = KeyBinding> {
    ["left", "right", "up", "down", "home", "end", "pageup", "pagedown", "shift-left", "shift-right", "shift-up", "shift-down"]
        .into_iter()
        .map(|keys| KeyBinding::new(keys, NoAction, Some(SLIDER_CTX)))
}

/// Where our own bindings (the built-in ones and the user's) lie in the app's list of bindings: [`rebind`] takes exactly these
/// out before it binds anew, leaving rf-ui and the desktop's bindings in place.
struct Bound(std::ops::Range<usize>);
impl Global for Bound {}

impl Bound {
    fn remaining(&self, map: &Keymap) -> Option<Vec<KeyBinding>> {
        if self.0.end > map.bindings().len() { return None; }
        let before = map.bindings().take(self.0.start);
        let after = map.bindings().skip(self.0.end);
        Some(before.chain(after).cloned().collect())
    }
}

/// Binds the built-in shortcuts and the user's own, from the settings and the keyboard layout as they are now: at startup, and
/// again whenever either changes. The bindings of an earlier call are taken out first.
///
/// WHY. Bindings could only be added, so a change was half done until the next start (a Discord report, 2026-12-04: "The hotkey
/// removed is still active": a shortcut set and then reset in Settings went on working; and a command given new keys kept its
/// built-in ones too). And the layout forms of Ctrl+Shift+digit ([`bind_layout_shifted`]) were made once, for the layout the
/// program started in (the same reporter: "Hotkeys like Ctrl+Shift+digit don't work in Russian layout reliably": Shift+2 is `@`
/// in English and `"` in Russian, so after a switch of layouts the keys were bound to nothing).
pub fn rebind(cx: &mut App) {
    let keymap = cx.key_bindings();
    // At startup there is nothing to replace. Keep the controls' freshly installed keys in place.
    if let Some(others) = cx.try_global::<Bound>().and_then(|bound| bound.remaining(&keymap.borrow())) {
        cx.clear_key_bindings();
        cx.bind_keys(others);
    }
    let start = keymap.borrow().bindings().len();
    bind(cx);
    bind_user(cx);
    let end = keymap.borrow().bindings().len();
    cx.set_global(Bound(start..end));
}

/// Whether this process has bound the file manager's shortcuts ([`rebind`] ran at startup).
pub(crate) fn is_bound(cx: &App) -> bool {
    cx.has_global::<Bound>()
}

/// User overrides from settings.toml `[keybindings]`. Invalid entries are logged and skipped.
fn bind_user(cx: &mut App) {
    let map = cx.global::<crate::settings::Settings>().keybindings.clone();
    let mut bindings = Vec::new();
    // (in the order recorded: of two commands on the same keys the one bound last runs, the most recently recorded, issue 5006)
    for (keys, action) in map.pairs() {
        // a command whose shortcut was taken away: no key (its built-in keys are left out by `bind_defaults`)
        if crate::keymap_editor::is_cleared(keys) {
            continue;
        }
        let name = if action.contains("::") { action.to_string() } else { format!("rustyfiles::{action}") };
        match cx.build_action(&name, None) {
            Ok(a) => match user_binding(keys, a, cx) {
                Ok(b) => bindings.push(b),
                Err(e) => log::warn!("keybinding {keys:?}: {e}"),
            },
            Err(e) => log::warn!("keybinding {keys:?} -> {action:?}: {e}"),
        }
    }
    cx.bind_keys(bindings);
}

/// A shortcut of the user's own, bound everywhere. One whose keys type a character ([`types_text`]) is left out while a text box
/// has the keyboard (the rename box, the address bar, a dialog's field), so the character is typed there.
///
/// WHY (issue 1031: "I set F as the shortcut for New folder; typing F in the new folder's name creates another one"). A binding is
/// matched before the text box is asked, and the box has no binding of its own for a letter, so the shortcut took every F typed.
pub(crate) fn user_binding(keys: &str, action: Box<dyn Action>, cx: &App) -> Result<KeyBinding, InvalidKeystrokeError> {
    // ("Input" is the context for every text box; a rule with `!` is false when it is anywhere on the focus path)
    // (Backspace and Delete alone belong to the text box as well: it passes them on when there is nothing to delete)
    let outside_text = if action.name() == SelectSameType.name() || action.name() == SelectSameStart.name() { KeyBindingContextPredicate::parse(SAME_TYPE_CTX).ok().map(std::rc::Rc::new) } else if types_text(keys) || deletes(keys) { KeyBindingContextPredicate::parse("!Input").ok().map(std::rc::Rc::new) } else { None };
    KeyBinding::load(keys, action, outside_text, false, None, cx)
}

/// Whether the first key types a character: a letter, digit, sign or space, with at most Shift held.
/// Even the first key of a sequence like "g g" would make the text box wait for the next one (issue 6325).
pub(crate) fn types_text(keys: &str) -> bool {
    let Some(stroke) = keys.split_whitespace().next() else { return false };
    // ("ctrl--" and "-" end with the minus key itself)
    let (mods, key) = if stroke == "-" {
        ("", "-")
    } else if let Some(m) = stroke.strip_suffix("--") {
        (m, "-")
    } else {
        stroke.rsplit_once('-').unwrap_or(("", stroke))
    };
    let typed = key == "space" || key.chars().count() == 1;
    typed && mods.split('-').all(|m| m.is_empty() || m.eq_ignore_ascii_case("shift"))
}

/// Binds built-in shortcuts, leaving out those of a command the user gave keys of their own in Settings: a custom shortcut
/// replaces the built-in one, as the shortcut editor shows it, so the old keys are free for another command. (With both bound,
/// the built-in one kept working, and in a nearer context such as the file list's it won over a custom one on the same keys.)
/// A shortcut set or reset in Settings binds everything anew ([`rebind`]), so this holds at once.
fn bind_defaults(cx: &mut App, bindings: impl IntoIterator<Item = KeyBinding>) {
    let custom: std::collections::HashSet<String> =
        cx.global::<crate::settings::Settings>().keybindings.pairs().map(|(_, a)| short_name(a).to_string()).collect();
    let own = own_deleting_keys(cx);
    let bindings = without_customized(bindings, &custom);
    cx.bind_keys(bindings.into_iter().filter(|b| !matches!(b.keystrokes(), [k] if !k.modifiers().modified() && own.iter().any(|o| o == k.key()))));
}

/// Whether the keys are Backspace or Delete alone.
fn deletes(keys: &str) -> bool {
    matches!(keys, "backspace" | "delete")
}

/// Of the user's own shortcuts, those that are Backspace or Delete alone. The built-in commands on them (back, Move to Recycle Bin)
/// are bound in the file list's own context, which is nearer than the user's everywhere, so there they would run instead
/// (issue 6080): they are left out.
fn own_deleting_keys(cx: &App) -> Vec<String> {
    cx.global::<crate::settings::Settings>().keybindings.pairs().map(|(keys, _)| keys).filter(|k| deletes(k)).map(str::to_string).collect()
}

/// Whether the user gave Backspace alone to a command: it then goes neither back nor to the folder above.
pub(crate) fn backspace_is_taken(s: &crate::settings::Settings) -> bool {
    s.keybindings.pairs().any(|(keys, _)| keys == "backspace")
}

/// "rustyfiles::DuplicateItems" → "DuplicateItems" (settings.toml may hold either).
fn short_name(action: &str) -> &str {
    action.rsplit("::").next().unwrap_or(action)
}

fn without_customized(bindings: impl IntoIterator<Item = KeyBinding>, custom: &std::collections::HashSet<String>) -> Vec<KeyBinding> {
    bindings.into_iter().filter(|b| !custom.contains(short_name(b.action().name()))).collect()
}

/// Only the locations that render the file list may use parent Backspace.
pub(crate) fn parent_backspace_list(location: &rf_core::Location) -> bool {
    matches!(location, rf_core::Location::Path(_) | rf_core::Location::Search { .. } | rf_core::Location::Tag(_) | rf_core::Location::Library { .. } | rf_core::Location::Shell { .. })
}

/// The outer FolderView focus also belongs to Settings and other non-list pages.
/// A shortcut recorder has priority over both eligible targets.
pub(crate) fn parent_backspace_target(
    location: &rf_core::Location, recording: bool, filter_empty_if_focused: Option<bool>,
    list_focused: bool, renaming: bool, query_empty: bool,
) -> bool {
    if recording || !parent_backspace_list(location) || renaming {
        return false;
    }
    filter_empty_if_focused.unwrap_or(list_focused && query_empty)
}

/// Backspace is handled before GPUI resolves its shortcut or the input's delete action.
/// Keep the press state across navigation and filter edits, until the key is released.
#[derive(Default)]
pub(crate) struct ParentBackspace {
    down: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BackspaceDecision {
    Pass,
    Consume,
    Navigate,
}

impl ParentBackspace {
    pub(crate) fn press(&mut self, key: &Keystroke, parent_mode: bool, empty_target: bool) -> BackspaceDecision {
        if key.key != "backspace" {
            return BackspaceDecision::Pass;
        }
        // Also remember presses that begin in a text field or with a modifier held:
        // repeats must not become navigation just because the filter becomes empty.
        let was_down = std::mem::replace(&mut self.down, true);
        if !parent_mode || !empty_target || key.modifiers.modified() {
            return BackspaceDecision::Pass;
        }
        if was_down { BackspaceDecision::Consume } else { BackspaceDecision::Navigate }
    }

    pub(crate) fn release(&mut self, key: &Keystroke) {
        if key.key == "backspace" {
            self.reset();
        }
    }

    pub(crate) fn reset(&mut self) {
        self.down = false;
    }
}

/// Whether the key is Enter with AltGr, as Windows sends it: Ctrl+Alt+Enter with the right Alt.
#[cfg(any(windows, test))]
fn is_altgr_enter(key: &Keystroke, altgr: impl FnOnce() -> bool) -> bool {
    let m = &key.modifiers;
    key.key == "enter" && m.control && m.alt && !m.shift && !m.platform && altgr()
}

/// AltGr+Enter in the file list is Alt+Enter, not Ctrl+Alt+Enter (issue 4572): on a layout with an AltGr key, the right Alt opened
/// the folder in a new window where Alt+Enter shows Properties. Keys the user gave a command themselves stay that command's.
/// Installed before the shortcut recorder, so that keys being recorded are still seen as recorded.
#[cfg(windows)]
pub fn altgr_enter(cx: &mut App) {
    cx.intercept_keystrokes(|ev, window, cx| {
        let in_list = ev.context_stack.last().is_some_and(|c| c.contains(FOLDER_CTX));
        if !in_list || !is_altgr_enter(&ev.keystroke, rf_win::inputlang::altgr_held) || crate::keymap_editor::capturing(cx).is_some() {
            return;
        }
        if cx.global::<crate::settings::Settings>().keybindings.pairs().any(|(keys, _)| keys == "ctrl-alt-enter") {
            return;
        }
        cx.stop_propagation();
        let mut key = ev.keystroke.clone();
        key.modifiers.control = false;
        // (once this key is done with)
        window.defer(cx, move |window, cx| {
            window.dispatch_keystroke(key, cx);
        });
    })
    .detach();
}

/// History navigation shortcuts: Alt+Left/Right plus hardware browser Back/Forward keys
/// (`VK_BROWSER_BACK` / `VK_BROWSER_FORWARD` on Windows, `XF86Back` / `XF86Forward` on Linux),
/// which older mice and multimedia keyboards send instead of `XBUTTON1` / `XBUTTON2` (issue 4578).
fn nav_bindings() -> [KeyBinding; 4] {
    [
        KeyBinding::new("alt-left", GoBack, None),
        KeyBinding::new("alt-right", GoForward, None),
        KeyBinding::new("back", GoBack, None),
        KeyBinding::new("forward", GoForward, None),
    ]
}

fn bind(cx: &mut App) {
    let f = Some(FOLDER_CTX);
    bind_defaults(cx, [KeyBinding::new("tab", LeaveTree, Some(TREE_CTX))]);
    // Paste in the folder tree too: a click there takes the keyboard and opens the folder, and the file
    // list binding below never reaches the tree, so the paste keys did nothing until F6 (issue 7149).
    bind_defaults(cx, [
        KeyBinding::new("ctrl-v", PasteItems, Some(TREE_CTX)),
        KeyBinding::new("shift-insert", PasteItems, Some(TREE_CTX)),
    ]);
    // Tab and Shift+Tab walk the window's panes: the address bar, the folder tree, the file list (issue 38: "TAB does not work
    // anywhere"), and in the Open / Save dialog the name box after the list, as in Windows' own dialog. In the list's own
    // context, nearer than the root's Tab; the tree's Shift+Tab goes up to the window's handler.
    bind_defaults(cx, [
        KeyBinding::new("tab", FocusNextPane, Some(FOLDER_CTX)),
        KeyBinding::new("shift-tab", FocusPrevPane, Some(FOLDER_CTX)),
        KeyBinding::new("shift-tab", FocusPrevPane, Some(TREE_CTX)),
        KeyBinding::new("tab", FocusNextPane, Some(PICK_NAME_CTX)),
        KeyBinding::new("shift-tab", FocusPrevPane, Some(PICK_NAME_CTX)),
    ]);
    bind_defaults(cx, [KeyBinding::new("tab", DialogNext, Some(DIALOG_CTX)), KeyBinding::new("shift-tab", DialogPrev, Some(DIALOG_CTX))]);
    bind_defaults(cx, slider_bindings());
    bind_defaults(cx, nav_bindings());
    bind_defaults(cx, [
        KeyBinding::new("alt-up", GoUp, None),
        KeyBinding::new("alt-home", GoHome, None),
        // Backspace goes back only from the list itself (issue 171: "after deleting letters rustyfiles navigates up"): a text box
        // in the view (the rename box, the filter) passes Backspace on when its caret is at the start, and that went back
        // Parent navigation intercepts the keystroke before actions and waits for release, so holding Backspace cannot run
        // past the last filter character or climb several folders (PR 1248).
        KeyBinding::new("backspace", BackspaceBack, f),
        KeyBinding::new("f5", Refresh, None),
        KeyBinding::new("ctrl-r", Refresh, None),
        KeyBinding::new("enter", OpenSelected, f),
        // the file under the cursor in DirectLook, the app's own viewer, whatever program Enter would give it to
        KeyBinding::new("ctrl-enter", OpenInDirectLook, f),
        KeyBinding::new("down", SelectNext, f),
        KeyBinding::new("up", SelectPrev, f),
        KeyBinding::new("home", SelectFirst, f),
        KeyBinding::new("end", SelectLast, f),
        KeyBinding::new("shift-home", ExtendFirst, f),
        KeyBinding::new("shift-end", ExtendLast, f),
        KeyBinding::new("shift-pagedown", ExtendPageDown, f),
        KeyBinding::new("shift-pageup", ExtendPageUp, f),
        KeyBinding::new("ctrl-a", SelectAll, f),
        KeyBinding::new("shift-down", ExtendNext, f),
        KeyBinding::new("shift-up", ExtendPrev, f),
        KeyBinding::new("pagedown", PageDown, f),
        KeyBinding::new("pageup", PageUp, f),
        KeyBinding::new("escape", ClearSelection, f),
        KeyBinding::new("alt-enter", Properties, f),
        KeyBinding::new("ctrl-c", CopyItems, f),
        KeyBinding::new("ctrl-x", CutItems, f),
        KeyBinding::new("ctrl-v", PasteItems, f),
        KeyBinding::new("ctrl-shift-v", PasteIntoSelected, f),
        // the old Windows chords, as in Explorer, Total Commander and FAR (a discussion of 2026-11-30)
        KeyBinding::new("ctrl-insert", CopyItems, f),
        KeyBinding::new("shift-insert", PasteItems, f),
        KeyBinding::new("delete", DeleteItems, f),
        KeyBinding::new("ctrl-d", DeleteItems, f),
        // (Ctrl+D deletes, as in Explorer; a copy beside the item has its own chord, issue 161)
        KeyBinding::new("ctrl-alt-d", DuplicateItems, f),
        // the selection into the other pane of a split tab (issue 152; F5 and F6 are Refresh and the pane switch here)
        KeyBinding::new("shift-f5", CopyToOtherPane, f),
        KeyBinding::new("shift-f6", MoveToOtherPane, f),
        KeyBinding::new("shift-delete", DeletePermanently, f),
        KeyBinding::new("f2", RenameItem, f),
        KeyBinding::new("f4", EditFiles, f),
        KeyBinding::new("ctrl-shift-n", NewFolder, f),
        KeyBinding::new("shift-f10", ShowContextMenu, f),
        KeyBinding::new("menu", ShowContextMenu, f),
        KeyBinding::new("ctrl-shift-c", CopyPath, f),
        KeyBinding::new("left", SelectLeft, f),
        KeyBinding::new("right", SelectRight, f),
        // (the selection grows sideways in the grid, as Shift+Up / Down grow it by a row: issue 908)
        KeyBinding::new("shift-left", ExtendLeft, f),
        KeyBinding::new("shift-right", ExtendRight, f),
        KeyBinding::new("ctrl-shift-1", ViewDetails, None),
        KeyBinding::new("ctrl-shift-2", ViewGrid, None),
        KeyBinding::new("ctrl-shift-3", ViewColumns, None),
        KeyBinding::new("ctrl-shift-4", ViewCards, None),
        KeyBinding::new("ctrl-shift-5", ViewList, None),
        KeyBinding::new("ctrl-shift-6", ViewPhotos, None),
        KeyBinding::new("ctrl-z", Undo, f),
        KeyBinding::new("alt-p", TogglePreview, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-shift-b", ToggleToolbar, None),
        KeyBinding::new("ctrl-y", Redo, f),
        KeyBinding::new("ctrl-shift-k", DuplicateTab, None),
        KeyBinding::new("ctrl-alt-c", CopyPathQuoted, f),
        KeyBinding::new("ctrl-alt-t", ToggleTheme, None),
        KeyBinding::new("ctrl-shift-d", ToggleDualPane, None),
        KeyBinding::new("shift-f2", ComparePanes, None),
        KeyBinding::new("alt-f1", DrivePickerLeft, None),
        KeyBinding::new("alt-f2", DrivePickerRight, None),
        KeyBinding::new("f6", SwitchPane, None),
        KeyBinding::new("ctrl-shift-p", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-alt-shift-r", RestartApp, None),
        KeyBinding::new("f1", ToggleCommandPalette, None),
        KeyBinding::new("ctrl-p", SearchFolderHistory, None),
        KeyBinding::new("ctrl-shift-a", SearchTabs, None),
        KeyBinding::new("ctrl-g", QuickJump, None),
        KeyBinding::new("ctrl-,", GoSettings, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-n", NewWindow, None),
        KeyBinding::new("ctrl-shift-s", AddToShelf, f),
        KeyBinding::new("ctrl-space", ToggleSelection, f),
        KeyBinding::new("ctrl-k", CalculateFolderSizes, f),
        // every group folded, or every group open again (issue 181)
        KeyBinding::new("ctrl-shift-g", ToggleAllGroups, f),
        KeyBinding::new("f11", ToggleFullscreen, None),
        KeyBinding::new("ctrl-=", ZoomIn, f),
        KeyBinding::new("ctrl-+", ZoomIn, f),
        KeyBinding::new("ctrl--", ZoomOut, f),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-shift-w", CloseActivePane, None),
        KeyBinding::new("ctrl-alt-enter", OpenInNewWindow, f),
        // Shift+Enter: the selected folder in a new tab, the keyboard way to the context menu row (issue 5113)
        KeyBinding::new("shift-enter", OpenSelectedInNewTab, f),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        // as in browsers (discussion 916: "CTRL+PAGE_UP ... CTRL+PAGE_DOWN ... exactly like the behavior we can see on browser tabs")
        KeyBinding::new("ctrl-pagedown", NextTab, None),
        KeyBinding::new("ctrl-pageup", PrevTab, None),
        KeyBinding::new("ctrl-shift-t", ReopenClosedTab, None),
        KeyBinding::new("ctrl-1", SelectTab1, None),
        KeyBinding::new("ctrl-2", SelectTab2, None),
        KeyBinding::new("ctrl-3", SelectTab3, None),
        KeyBinding::new("ctrl-4", SelectTab4, None),
        KeyBinding::new("ctrl-5", SelectTab5, None),
        KeyBinding::new("ctrl-6", SelectTab6, None),
        KeyBinding::new("ctrl-7", SelectTab7, None),
        KeyBinding::new("ctrl-8", SelectTab8, None),
        KeyBinding::new("ctrl-9", SelectTab9, None),
        KeyBinding::new("ctrl-l", FocusAddress, None),
        KeyBinding::new("alt-d", FocusAddress, None),
        KeyBinding::new("ctrl-f", FocusSearch, None),
        KeyBinding::new("ctrl-e", FocusSearch, None),
        // the "Filter by" strip, which could only be opened with the mouse before
        KeyBinding::new("ctrl-shift-f", ToggleFilter, None),
        KeyBinding::new("ctrl-h", ToggleHidden, None),
        KeyBinding::new("ctrl-shift-`", OpenTerminal, None),
    ]);
    bind_layout_shifted(cx);
    bind_layout_digits(cx);
}

thread_local! {
    /// The layout forms last written to the log (written again only when they change).
    static LAYOUT_FORMS: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// GPUI reports Shift+digit as the layout's shifted character without Shift (Turkish Q:
/// Ctrl+Shift+2 arrives as `ctrl-'`), so `ctrl-shift-2` alone never fires. Bind the
/// layout-specific form too. It is the form of the layout in use now: [`rebind`] runs this again when the layout changes.
fn bind_layout_shifted(cx: &mut App) {
    // (virtual key, action)
    let wanted: [(u16, Box<dyn Fn() -> Box<dyn Action>>); 7] = [
        (0x31, Box::new(|| Box::new(ViewDetails))),
        (0x32, Box::new(|| Box::new(ViewGrid))),
        (0x33, Box::new(|| Box::new(ViewColumns))),
        (0x34, Box::new(|| Box::new(ViewCards))),
        (0x35, Box::new(|| Box::new(ViewList))),
        (0x36, Box::new(|| Box::new(ViewPhotos))),
        (0xC0, Box::new(|| Box::new(OpenTerminal))), // VK_OEM_3 (` on US layouts)
    ];
    let mut bindings = Vec::new();
    let mut forms = Vec::new();
    for (vk, action) in wanted {
        let Some(ch) = rf_win::keys::shifted_char(vk) else { continue };
        for keys in shifted_forms_for(&ch) {
            match KeyBinding::load(&keys, action(), None, false, None, cx) {
                Ok(b) => {
                    bindings.push(b);
                    forms.push(keys);
                }
                Err(e) => log::debug!("layout binding {keys:?}: {e}"),
            }
        }
    }
    // (one line a layout: a report of "Ctrl+Shift+2 does nothing" can be read against it)
    let forms = forms.join(" ");
    let said = LAYOUT_FORMS.with(|f| f.replace(forms.clone()));
    if said != forms {
        log::info!(target: "rustyfiles::start", "shortcuts: Ctrl+Shift+1..6 and the terminal's keys arrive as [{forms}] on this keyboard layout");
    }
    bind_defaults(cx, bindings);
}

/// The `ctrl-...` binding keys for a shifted character from [`rf_win::keys::shifted_char`].
///
/// ASCII letters and digits are skipped (on AZERTY Shift+& gives `1`, which would steal `ctrl-1`).
/// Non-ASCII letters (such as Russian/Ukrainian `ё` on `VK_OEM_3`) are kept: GPUI's Windows backend
/// reports `ToUnicode` output without lowercasing it, so `Ctrl+Shift+VK_OEM_3` arrives as `ctrl-Ё`
/// while `shifted_char` returns lowercase `ё`. Bind both so it matches either case.
fn shifted_forms_for(ch: &str) -> Vec<String> {
    if ch.is_empty() || ch.chars().any(|c| c.is_ascii_alphanumeric()) || matches!(ch, "+" | "-" | "=") {
        return Vec::new();
    }
    let mut forms = vec![format!("ctrl-{ch}")];
    let upper = ch.to_uppercase();
    if upper != ch {
        forms.push(format!("ctrl-{upper}"));
    }
    forms
}

/// Whether `key` (the name GPUI gives a top-row digit key pressed with Ctrl on this layout) should get its own Ctrl+1..9 binding: not
/// when it is a digit (`ctrl-1` is bound already), an ASCII letter (it would take a Ctrl+letter command) or a key the zoom uses.
fn digit_form_wanted(key: &str) -> bool {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else { return false };
    !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '=')
}

/// Ctrl+1..9 (switch to tab N) in the layout's own form of the top-row keys.
///
/// WHY (Discord thread 1583926719524642978, French AZERTY, since 1.3.x): GPUI names a top-row key pressed without Shift by the
/// layout's unshifted character, so Ctrl+2 there arrives as `ctrl-é` and `ctrl-2` matched only the numpad (and Ctrl+Shift+2, whose
/// shifted character is the digit).
fn bind_layout_digits(cx: &mut App) {
    let actions: [Box<dyn Fn() -> Box<dyn Action>>; 9] = [
        Box::new(|| Box::new(SelectTab1)),
        Box::new(|| Box::new(SelectTab2)),
        Box::new(|| Box::new(SelectTab3)),
        Box::new(|| Box::new(SelectTab4)),
        Box::new(|| Box::new(SelectTab5)),
        Box::new(|| Box::new(SelectTab6)),
        Box::new(|| Box::new(SelectTab7)),
        Box::new(|| Box::new(SelectTab8)),
        Box::new(|| Box::new(SelectTab9)),
    ];
    let mut bindings = Vec::new();
    for (i, action) in actions.iter().enumerate() {
        let Some(ch) = rf_win::keys::unshifted_char(0x31 + i as u16) else { continue };
        if !digit_form_wanted(&ch) {
            continue;
        }
        let keys = format!("ctrl-{ch}");
        match KeyBinding::load(&keys, action(), None, false, None, cx) {
            Ok(b) => bindings.push(b),
            Err(e) => log::debug!("layout binding {keys:?}: {e}"),
        }
    }
    bind_defaults(cx, bindings);
}

#[cfg(test)]
mod tests {
    // (not `super::*`: gpui's `test` macro would take the place of `#[test]`)
    use super::{BackspaceDecision, DuplicateItems, FOLDER_CTX, NewTab, ParentBackspace, ZoomIn, nav_bindings, parent_backspace_target, short_name, types_text, without_customized};
    use rf_core::Location;
    use gpui::{Action, KeyBinding, Keymap, Keystroke, OperatingSystem};

    #[test]
    fn non_ascii_shifted_keys_keep_both_cases_while_ascii_alnum_is_skipped() {
        assert_eq!(super::shifted_forms_for("~"), ["ctrl-~"]);
        assert_eq!(super::shifted_forms_for("₴"), ["ctrl-₴"]);
        assert_eq!(super::shifted_forms_for("ё"), ["ctrl-ё", "ctrl-Ё"]);
        assert!(super::shifted_forms_for("1").is_empty(), "AZERTY Shift+& must not steal ctrl-1");
        assert!(super::shifted_forms_for("a").is_empty(), "ASCII letters must not steal ctrl-letter");
        assert!(super::shifted_forms_for("+").is_empty(), "Ctrl++ stays zoom");
        assert!(super::shifted_forms_for("-").is_empty(), "Ctrl+- stays zoom");
        assert!(super::shifted_forms_for("=").is_empty(), "Ctrl+= stays zoom");
        assert!(super::shifted_forms_for("").is_empty());
    }

    #[test]
    fn only_layout_digit_forms_that_take_nothing_else_are_bound() {
        // French AZERTY's top row: & é " ' ( - è _ ç
        for k in ["&", "é", "\"", "'", "(", "è", "_", "ç"] {
            assert!(super::digit_form_wanted(k), "{k}");
        }
        // a digit is bound already, a letter is a Ctrl+letter command, the minus is Zoom out; "ab" is no one key
        for k in ["2", "a", "-", "+", "=", "ab", ""] {
            assert!(!super::digit_form_wanted(k), "{k}");
        }
    }

    #[test]
    fn rebinding_keeps_control_keys_and_later_window_bindings_once() {
        let map = Keymap::new(vec![
            KeyBinding::new("tab", rf_ui::input::NextField, Some("RfField")),
            KeyBinding::new("ctrl-t", NewTab, None),
            KeyBinding::new("ctrl-d", DuplicateItems, None),
            KeyBinding::new("ctrl-+", ZoomIn, Some("DesktopView")),
        ]);
        let kept = super::Bound(1..3).remaining(&map).unwrap();
        let names: Vec<_> = kept.iter().map(|b| b.action().name()).collect();
        assert_eq!(names, ["rf_field::NextField", "rustyfiles::ZoomIn"]);
        assert!(super::Bound(1..5).remaining(&map).is_none());
    }

    /// The list's shortcuts are all around a slider in Settings; its keys must reach it, and only its keys.
    #[test]
    fn a_slider_keeps_its_keys_from_the_lists_shortcuts() {
        use super::{SLIDER_CTX, SelectAll, SelectRight, slider_bindings};
        let list = [KeyBinding::new("right", SelectRight, Some(FOLDER_CTX)), KeyBinding::new("ctrl-a", SelectAll, Some(FOLDER_CTX))];
        // (whichever of the two is bound first)
        for map in [Keymap::new(list.iter().cloned().chain(slider_bindings()).collect()), Keymap::new(slider_bindings().chain(list.iter().cloned()).collect())] {
            let runs = |keys: &str, contexts: &[&str]| {
                let contexts: Vec<_> = contexts.iter().map(|c| gpui::KeyContext::parse(c).unwrap()).collect();
                !map.bindings_for_input(&[key(keys)], &contexts).0.is_empty()
            };
            assert!(runs("right", &[FOLDER_CTX]) && !runs("right", &[FOLDER_CTX, SLIDER_CTX]));
            assert!(runs("ctrl-a", &[FOLDER_CTX, SLIDER_CTX]));
        }
    }

    #[test]
    fn a_key_given_to_select_the_same_type_works_in_the_file_list_only() {
        use super::{SelectSameType, SAME_TYPE_CTX};
        // (it has no key of its own: Ctrl+S is "save" everywhere else)
        let map = Keymap::new(vec![KeyBinding::new("ctrl-s", SelectSameType, Some(SAME_TYPE_CTX))]);
        let runs = |contexts: &[&str]| {
            let contexts: Vec<_> = contexts.iter().map(|c| gpui::KeyContext::parse(c).unwrap()).collect();
            !map.bindings_for_input(&[key("ctrl-s")], &contexts).0.is_empty()
        };
        assert!(runs(&[FOLDER_CTX]));
        assert!(!runs(&["Workspace"]));
        assert!(!runs(&[FOLDER_CTX, "Input"]));
        assert_eq!(SelectSameType.name(), "rustyfiles::SelectSameType");
    }

    #[test]
    fn saved_shortcuts_keep_their_action_names() {
        assert_eq!(NewTab.name(), "rustyfiles::NewTab");
        #[cfg(windows)]
        assert_eq!(crate::shell::desktop::IconsLarge.name(), "rustyfiles_desktop::IconsLarge");
    }

    fn key(keys: &str) -> Keystroke {
        Keystroke::parse_with_os(keys, OperatingSystem::Windows).unwrap()
    }

    #[test]
    fn only_enter_with_altgr_is_taken_for_alt_enter() {
        assert!(super::is_altgr_enter(&key("ctrl-alt-enter"), || true));
        assert!(!super::is_altgr_enter(&key("ctrl-alt-enter"), || false), "left Ctrl + left Alt opens a new window");
        for other in ["enter", "alt-enter", "ctrl-enter", "ctrl-alt-shift-enter", "ctrl-alt-win-enter", "ctrl-alt-d"] {
            assert!(!super::is_altgr_enter(&key(other), || true), "{other}");
        }
    }

    #[test]
    fn parent_backspace_navigates_once_until_release() {
        let mut state = ParentBackspace::default();
        let backspace = key("backspace");
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Navigate);
        // Simulate repeat events, even if dispatch no longer carries the held-key flag.
        for _ in 0..5 {
            assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Consume);
        }
        state.release(&key("a"));
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Consume);
        state.release(&backspace);
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Navigate);
    }

    #[test]
    fn clearing_the_filter_does_not_navigate_until_a_new_press() {
        let mut state = ParentBackspace::default();
        let backspace = key("backspace");
        assert_eq!(state.press(&backspace, true, false), BackspaceDecision::Pass);
        assert_eq!(state.press(&backspace, true, false), BackspaceDecision::Pass);
        // The same press is still held after the final character was deleted.
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Consume);
        state.release(&backspace);
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Navigate);
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Consume);
    }

    #[test]
    fn parent_backspace_leaves_history_other_inputs_and_modified_keys_alone() {
        let mut state = ParentBackspace::default();
        let backspace = key("backspace");
        for _ in 0..3 {
            assert_eq!(state.press(&backspace, false, true), BackspaceDecision::Pass);
        }
        state.release(&backspace);
        assert_eq!(state.press(&backspace, true, false), BackspaceDecision::Pass);
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Consume);
        state.release(&backspace);
        for keys in ["shift-backspace", "ctrl-backspace", "alt-left", "alt-up"] {
            let k = key(keys);
            assert_eq!(state.press(&k, true, true), BackspaceDecision::Pass);
            state.release(&k);
        }
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Navigate);
        state.reset(); // a window can lose the corresponding key-up when deactivated
        assert_eq!(state.press(&backspace, true, true), BackspaceDecision::Navigate);
    }

    #[test]
    fn parent_backspace_yields_to_shortcut_recording_even_with_list_focus() {
        let folder = Location::Path("C:\\test".into());
        let mut state = ParentBackspace::default();
        let backspace = key("backspace");
        for filter in [None, Some(true)] {
            let target = parent_backspace_target(&folder, true, filter, true, false, true);
            assert!(!target);
            assert_eq!(state.press(&backspace, true, target), BackspaceDecision::Pass);
            state.release(&backspace);
        }
        let target = parent_backspace_target(&folder, false, None, true, false, true);
        assert_eq!(state.press(&backspace, true, target), BackspaceDecision::Navigate);
    }

    #[test]
    fn parent_backspace_excludes_settings_and_other_non_list_pages() {
        for page in [Location::Settings, Location::Home, Location::Downloads, Location::RecycleBin, Location::DiskUsage("C:\\test".into())] {
            for filter in [None, Some(true)] {
                assert!(!parent_backspace_target(&page, false, filter, true, false, true));
            }
        }
    }

    #[test]
    fn parent_backspace_only_uses_exact_list_or_empty_filter_focus() {
        let folder = Location::Path("C:\\test".into());
        assert!(parent_backspace_target(&folder, false, None, true, false, true));
        assert!(parent_backspace_target(&folder, false, Some(true), false, false, true));
        assert!(!parent_backspace_target(&folder, false, Some(false), true, false, true));
        assert!(!parent_backspace_target(&folder, false, None, false, false, true));
        assert!(!parent_backspace_target(&folder, false, None, true, true, true));
        assert!(!parent_backspace_target(&folder, false, None, true, false, false));
    }

    #[test]
    fn a_custom_shortcut_takes_the_place_of_the_built_in_one() {
        let defaults = || {
            [
                KeyBinding::new("ctrl-alt-d", DuplicateItems, Some(FOLDER_CTX)),
                KeyBinding::new("ctrl-=", ZoomIn, Some(FOLDER_CTX)),
                KeyBinding::new("ctrl-+", ZoomIn, Some(FOLDER_CTX)),
                KeyBinding::new("ctrl-t", NewTab, None),
            ]
        };
        let names = |b: Vec<KeyBinding>| b.iter().map(|b| short_name(b.action().name()).to_string()).collect::<Vec<_>>();
        // nothing customized: every built-in binding stays
        assert_eq!(without_customized(defaults(), &Default::default()).len(), 4);
        // settings.toml may name the action with or without its namespace; all of its built-in keys go
        let custom = ["DuplicateItems".to_string(), short_name("rustyfiles::ZoomIn").to_string()].into_iter().collect();
        assert_eq!(names(without_customized(defaults(), &custom)), ["NewTab"]);
    }

    #[test]
    fn a_shortcut_that_types_a_character_is_known_from_one_that_does_not() {
        // (issue 1031: F as the shortcut for a new folder)
        for keys in ["f", "F", "shift-f", "1", "-", "shift--", "/", "space", "shift-space", "ğ", "g g", "shift-f ctrl-n", "space g"] {
            assert!(types_text(keys), "{keys}");
        }
        for keys in ["ctrl-f", "alt-f", "ctrl-shift-n", "win-e", "ctrl--", "f2", "f12", "delete", "enter", "shift-f10", "ctrl-k ctrl-f", "ctrl-k g", "f2 g", "back", "forward", ""] {
            assert!(!types_text(keys), "{keys}");
        }
    }

    #[test]
    fn only_backspace_and_delete_alone_are_kept_for_text_boxes() {
        assert!(super::deletes("backspace") && super::deletes("delete"));
        for keys in ["ctrl-backspace", "shift-delete", "f2", ""] {
            assert!(!super::deletes(keys), "{keys}");
        }
    }

    #[test]
    fn browser_back_and_forward_keys_bind_to_history_navigation() {
        let bindings = nav_bindings();
        for os in [OperatingSystem::Windows, OperatingSystem::Linux] {
            let back = Keystroke::parse_with_os("back", os).unwrap();
            let forward = Keystroke::parse_with_os("forward", os).unwrap();
            assert!(
                bindings.iter().any(|b| matches!(b.keystrokes(), [k] if back.should_match(k)) && short_name(b.action().name()) == "GoBack"),
                "browser back key must trigger GoBack on {os:?}"
            );
            assert!(
                bindings.iter().any(|b| matches!(b.keystrokes(), [k] if forward.should_match(k)) && short_name(b.action().name()) == "GoForward"),
                "browser forward key must trigger GoForward on {os:?}"
            );
        }
        let custom = ["GoBack".to_string()].into_iter().collect();
        let remaining = without_customized(bindings, &custom);
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|b| short_name(b.action().name()) == "GoForward"));
    }
}
