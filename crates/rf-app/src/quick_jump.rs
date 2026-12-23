//! Quick jump overlay (Ctrl+G): switch directly to open rustyfiles / File Explorer folders,
//! bookmarks, recent folders, or fuzzy-search folders and files across every indexed drive
//! (with Everything as a fallback when running and rustyfiles' index has no ready drive).
//!
//! Designed especially for the Open/Save file dialog (Listary-style Ctrl+G quick switch and
//! whole-disk folder/file locator), and equally usable in main rustyfiles windows.
//! All index queries and IShellWindows reads run off the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rf_ui::input::{InputEvent, InputState};
use rf_ui::scrollbar::{Scrollbar, ScrollbarMode};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::bookmarks::Bookmark;
use crate::theme::{self, Palette};

/// Context in which Quick Jump was opened (decides ranking priority and placeholder text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpMode {
    Workspace,
    PickerOpen,
    PickerSave,
    PickerFolder,
}

impl JumpMode {
    pub fn folders_only(self) -> bool {
        self == JumpMode::PickerFolder
    }
}

/// Where a candidate came from (higher origins take precedence on duplicates and carry a short tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    OpenRustyFiles = 0,
    OpenExplorer = 1,
    Bookmark = 2,
    Recent = 3,
    Indexed = 4,
}

impl Origin {
    fn tag(self) -> Option<&'static str> {
        match self {
            Origin::OpenRustyFiles => Some(crate::t!("Open")),
            Origin::OpenExplorer => Some(crate::t!("Explorer")),
            Origin::Bookmark => Some(crate::t!("Bookmark")),
            Origin::Recent => Some(crate::t!("Recent")),
            Origin::Indexed => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub origin: Origin,
}

impl Entry {
    pub fn folder(path: PathBuf, origin: Origin) -> Self {
        let name = rf_core::history::display_name(&path);
        Self { path, name, is_dir: true, origin }
    }

    pub fn from_disk(path: PathBuf, is_dir: bool) -> Self {
        let name = if is_dir {
            rf_core::history::display_name(&path)
        } else {
            crate::quick_search::file_name(&path)
        };
        Self { path, name, is_dir, origin: Origin::Indexed }
    }
}

/// What happened when searching the disk index (for a subtle hint when no indexed drives answered).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IndexHint {
    Ready,
    Building,
    Off,
}

pub enum QuickJumpEvent {
    Dismiss,
    /// Navigate the active folder view to a folder (preserving any typed Save file name).
    NavigateFolder(PathBuf),
    /// Open/pick a file in picker mode, or reveal it in its parent folder when `reveal_only` is true or in a main window.
    PickFile { path: PathBuf, reveal_only: bool },
    /// A directly typed absolute or `%VAR%` path (resolved off-thread by the workspace).
    TypedPath(String),
}

impl EventEmitter<QuickJumpEvent> for QuickJump {}

const VISIBLE: usize = 11;
const MAX_ROWS: usize = 40;
const ROW_H: f32 = 38.;
const ROW_GAP: f32 = 2.;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(60);

/// Case-folded key for deduplicating Windows paths regardless of trailing separators.
pub(crate) fn path_key(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    if trimmed.len() == 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        format!("{}\\", trimmed.to_lowercase())
    } else {
        trimmed.to_lowercase()
    }
}

/// Whether `q` looks like a direct path (`C:\...`, `\\server\share`, `%USERPROFILE%\...`).
fn as_typed_path(q: &str) -> Option<String> {
    let t = q.trim().trim_matches('"');
    let b = t.as_bytes();
    let looks = (b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()) || t.starts_with("\\\\") || t.starts_with('%');
    looks.then(|| t.to_string())
}

/// Flattens local folder/file bookmarks (skipping web URLs) in display order.
pub(crate) fn local_bookmarks(items: &[Bookmark]) -> Vec<Entry> {
    fn walk(items: &[Bookmark], out: &mut Vec<Entry>) {
        for item in items {
            match item {
                Bookmark::Link { name, target } => {
                    if let Some(path) = crate::bookmarks::local_path(target) {
                        let label = if name.trim().is_empty() { rf_core::history::display_name(&path) } else { name.clone() };
                        out.push(Entry { path, name: label, is_dir: true, origin: Origin::Bookmark });
                    }
                }
                Bookmark::Folder { children, .. } => walk(children, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(items, &mut out);
    out
}

/// Picks the best single token from a possibly multi-word query to pass into `nameindex::search_ranked_entries`.
/// Uses the longest word (breaking ties toward the last word, which is usually the leaf file/folder name).
pub(crate) fn index_search_token(query: &str) -> Option<String> {
    let mut best: Option<&str> = None;
    for w in query.split_whitespace() {
        let trimmed = w.trim_matches(['\\', '/']);
        if trimmed.is_empty() {
            continue;
        }
        let better = match best {
            None => true,
            Some(prev) => trimmed.chars().count() >= prev.chars().count(),
        };
        if better {
            best = Some(trimmed);
        }
    }
    best.map(str::to_string)
}

/// Multi-word fuzzy match score against an entry's name and full path.
/// Every whitespace-separated folded word must match either the name (weighted higher) or the path.
pub(crate) fn match_entry(name: &str, path_str: &str, words: &[String]) -> Option<i32> {
    if words.is_empty() {
        return Some(0);
    }
    let folded_name = crate::quick_search::fold(name);
    let folded_path = crate::quick_search::fold(path_str);
    let mut total = 0i32;
    for w in words {
        let exact = if folded_name == *w {
            120
        } else if folded_name.starts_with(w.as_str()) {
            40
        } else {
            0
        };
        let short = (32 - folded_name.chars().count() as i32).max(0);
        let by_name = crate::command_palette::score(&folded_name, w).map(|s| s + 40 + exact + short);
        let by_path = crate::command_palette::score(&folded_path, w);
        total += by_name.max(by_path)?;
    }
    Some(total)
}

fn origin_bonus(origin: Origin, is_dir: bool, mode: JumpMode) -> i32 {
    let base = match origin {
        Origin::OpenRustyFiles => 160,
        Origin::OpenExplorer => 130,
        Origin::Bookmark => 95,
        Origin::Recent => 50,
        Origin::Indexed => 0,
    };
    let dir_bonus = if is_dir {
        match mode {
            JumpMode::PickerSave => 120,
            JumpMode::PickerOpen | JumpMode::Workspace => 25,
            JumpMode::PickerFolder => 0,
        }
    } else {
        0
    };
    base + dir_bonus
}

/// Merges local candidates (open windows, bookmarks, recent folders) with indexed disk hits for `raw_query`. Pure.
pub(crate) fn merge_rows(
    mode: JumpMode,
    current_dir: Option<&Path>,
    raw_query: &str,
    locals: &[Entry],
    indexed: &[Entry],
) -> (Option<String>, Vec<Entry>) {
    let typed = as_typed_path(raw_query);
    let folded = crate::quick_search::fold(raw_query.trim());
    let words: Vec<String> = folded.split_whitespace().map(str::to_string).collect();
    let current_key = current_dir.map(path_key);

    if words.is_empty() {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for e in locals {
            if mode.folders_only() && !e.is_dir {
                continue;
            }
            let k = path_key(&e.path);
            if current_key.as_deref() == Some(k.as_str()) {
                continue;
            }
            if seen.insert(k) {
                out.push(e.clone());
                if out.len() >= MAX_ROWS {
                    break;
                }
            }
        }
        return (typed, out);
    }

    let mut seen = HashSet::new();
    let mut scored: Vec<(i32, Origin, usize, Entry)> = Vec::new();
    for (idx, e) in locals.iter().chain(indexed.iter()).enumerate() {
        if mode.folders_only() && !e.is_dir {
            continue;
        }
        let k = path_key(&e.path);
        if !seen.insert(k) {
            continue;
        }
        let path_str = e.path.to_string_lossy();
        let Some(m) = match_entry(&e.name, &path_str, &words) else { continue };
        let depth = e.path.components().count() as i32;
        let total = m + origin_bonus(e.origin, e.is_dir, mode) - depth * 3;
        scored.push((total, e.origin, idx, e.clone()));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    scored.truncate(MAX_ROWS);
    (typed, scored.into_iter().map(|(_, _, _, e)| e).collect())
}

/// Queries rustyfiles' whole-disk name index (falling back to Everything when running and no built-in root is ready).
/// Blocking: must run off the UI thread.
fn search_disk(query: &str, mode: JumpMode, index_on: bool, include_hidden: bool) -> (Vec<Entry>, IndexHint) {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return (Vec::new(), IndexHint::Ready);
    }
    let dirs_only = mode.folders_only();
    let folded = crate::quick_search::fold(trimmed);
    let words: Vec<String> = folded.split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return (Vec::new(), IndexHint::Ready);
    }
    let Some(token) = index_search_token(trimmed) else {
        return (Vec::new(), IndexHint::Ready);
    };
    let token_folded = crate::quick_search::fold(&token);
    let glob = token.contains(['*', '?']);
    let per_root = if words.len() > 1 { 180 } else { 60 };

    let status = rf_win::indexer::status();
    let mut ready_roots = 0usize;
    let mut building = index_on && status.is_empty();
    let mut entries = Vec::new();
    let mut seen = HashSet::new();

    for (root, state, _, _) in status {
        match state {
            rf_win::indexer::State::Ready => ready_roots += 1,
            rf_win::indexer::State::Building => {
                building = true;
                continue;
            }
            rf_win::indexer::State::Failed => continue,
        }
        let rank = |name: &str| if glob { Some(500) } else { crate::quick_search::score(name, &token_folded) };
        if let Some(found) = rf_win::indexer::search_ranked_entries(&token, &root, include_hidden, dirs_only, per_root, &rank) {
            for (_, path, is_dir) in found {
                let k = path_key(&path);
                if !seen.insert(k) {
                    continue;
                }
                let entry = Entry::from_disk(path, is_dir);
                if words.len() == 1 || match_entry(&entry.name, &entry.path.to_string_lossy(), &words).is_some() {
                    entries.push(entry);
                }
            }
        }
    }

    if ready_roots > 0 {
        return (entries, IndexHint::Ready);
    }

    // Fallback: if rustyfiles' index is off or still building, Everything answers in milliseconds when running.
    if rf_win::everything::available() {
        let ev_hits = rf_win::everything::search(trimmed, dirs_only, 150);
        let out = ev_hits.into_iter().map(|(p, is_dir)| Entry::from_disk(p, is_dir)).collect();
        return (out, IndexHint::Ready);
    }

    let hint = if building { IndexHint::Building } else if !index_on { IndexHint::Off } else { IndexHint::Ready };
    (entries, hint)
}

pub struct QuickJump {
    input: Entity<InputState>,
    mode: JumpMode,
    current_dir: Option<PathBuf>,
    index_on: bool,
    include_hidden: bool,
    /// Open rustyfiles windows, open Explorer windows (loaded async), bookmarks, recent folders.
    locals: Vec<Entry>,
    /// Whole-disk index / Everything hits for the current query.
    indexed: Vec<Entry>,
    typed_path: Option<String>,
    rows: Vec<Entry>,
    selected: usize,
    hint: IndexHint,
    search_gen: u64,
    scroll: ScrollHandle,
    _sub: Subscription,
    _search_task: Option<Task<()>>,
    _explorer_task: Option<Task<()>>,
}

impl QuickJump {
    pub fn new(
        mode: JumpMode,
        current_dir: Option<PathBuf>,
        open_rusty: Vec<PathBuf>,
        bookmarks: Vec<Bookmark>,
        recent: Vec<crate::folder_history::Visit>,
        index_on: bool,
        include_hidden: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder = match mode {
            JumpMode::PickerFolder => crate::t!("Quick jump: switch folder or search drives…"),
            JumpMode::PickerSave => crate::t!("Quick jump: switch save folder or search drives…"),
            JumpMode::PickerOpen | JumpMode::Workspace => crate::t!("Quick jump: open folders, bookmarks, or search drives…"),
        };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => this.on_query_change(window, cx),
            InputEvent::PressEnter { .. } => this.activate_selected(false, cx),
            _ => {}
        });
        input.update(cx, |s, cx| s.focus(window, cx));

        let mut locals = Vec::new();
        for p in open_rusty {
            locals.push(Entry::folder(p, Origin::OpenRustyFiles));
        }
        locals.extend(local_bookmarks(&bookmarks));
        for v in recent {
            locals.push(Entry::folder(v.path, Origin::Recent));
        }

        // Load open File Explorer folders off the UI thread so IShellWindows COM never blocks rendering.
        let explorer_task = cx.spawn_in(window, async move |this, cx| {
            let folders = cx.background_executor().spawn(async move { rf_win::look::target::open_explorer_folders() }).await;
            if folders.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                // Insert Explorer open folders right after rustyfiles' own open folders.
                let insert_at = this.locals.iter().take_while(|e| e.origin == Origin::OpenRustyFiles).count();
                let explorer_entries = folders.into_iter().map(|p| Entry::folder(p, Origin::OpenExplorer));
                this.locals.splice(insert_at..insert_at, explorer_entries);
                this.rebuild_rows(false, cx);
            });
        });

        let mut this = Self {
            input,
            mode,
            current_dir,
            index_on,
            include_hidden,
            locals,
            indexed: Vec::new(),
            typed_path: None,
            rows: Vec::new(),
            selected: 0,
            hint: IndexHint::Ready,
            search_gen: 0,
            scroll: ScrollHandle::new(),
            _sub: sub,
            _search_task: None,
            _explorer_task: Some(explorer_task),
        };
        this.rebuild_rows(true, cx);
        this
    }

    fn on_query_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_gen = self.search_gen.wrapping_add(1);
        let generation = self.search_gen;
        let raw = self.input.read(cx).value().to_string();
        if raw.trim().is_empty() {
            self._search_task = None;
            self.indexed.clear();
            self.hint = IndexHint::Ready;
            self.rebuild_rows(true, cx);
            return;
        }
        // Immediately filter in-memory open/bookmarked/recent folders, then stream in whole-disk hits.
        self.indexed.clear();
        self.rebuild_rows(true, cx);

        let mode = self.mode;
        let index_on = self.index_on;
        let include_hidden = self.include_hidden;
        self._search_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let (hits, hint) = cx.background_executor().spawn(async move { search_disk(&raw, mode, index_on, include_hidden) }).await;
            let _ = this.update(cx, |this, cx| {
                if this.search_gen != generation {
                    return;
                }
                this.indexed = hits;
                this.hint = hint;
                this.rebuild_rows(false, cx);
            });
        }));
    }

    fn rebuild_rows(&mut self, reset_selection: bool, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        let (typed, rows) = merge_rows(self.mode, self.current_dir.as_deref(), &raw, &self.locals, &self.indexed);
        self.typed_path = typed;
        self.rows = rows;
        let total = self.row_count();
        if reset_selection || total == 0 {
            self.selected = 0;
            self.scroll.set_offset(point(px(0.), px(0.)));
        } else if self.selected >= total {
            self.selected = total - 1;
        }
        cx.notify();
    }

    fn row_count(&self) -> usize {
        self.rows.len() + usize::from(self.typed_path.is_some())
    }

    fn activate_selected(&mut self, reveal_only: bool, cx: &mut Context<Self>) {
        let mut ix = self.selected;
        if let Some(raw) = &self.typed_path {
            if ix == 0 {
                cx.emit(QuickJumpEvent::TypedPath(raw.clone()));
                return;
            }
            ix -= 1;
        }
        let Some(entry) = self.rows.get(ix) else { return };
        if entry.is_dir {
            cx.emit(QuickJumpEvent::NavigateFolder(entry.path.clone()));
        } else {
            cx.emit(QuickJumpEvent::PickFile { path: entry.path.clone(), reveal_only });
        }
    }

    fn render_row(&self, ix: usize, icon: L, label: String, tag: Option<&'static str>, detail: String, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let sel = ix == self.selected;
        h_flex()
            .id(("qj-row", ix))
            .h(px(ROW_H))
            .flex_shrink_0()
            .px_3()
            .gap_2p5()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .text_sm()
            .cursor_pointer()
            .when(sel, |d| d.bg(p.selection))
            .when(!sel, |d| d.hover(|s| s.bg(p.hover)))
            .child(Icon::new(icon).size(icon::MD).text_color(if sel { p.accent } else { p.text_secondary }))
            .child(div().flex_shrink_0().max_w(px(220.)).overflow_hidden().text_ellipsis().whitespace_nowrap().child(label))
            .when_some(tag, |d, t| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.hover)
                        .border_1()
                        .border_color(p.border)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(t),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_right()
                    .text_xs()
                    .text_color(p.text_tertiary)
                    .child(detail),
            )
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                this.selected = ix;
                this.activate_selected(ev.modifiers().control, cx);
            }))
            .into_any_element()
    }
}

impl Render for QuickJump {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let mut list = v_flex()
            .id("quick-jump-list")
            .gap(px(ROW_GAP))
            .max_h(px(VISIBLE as f32 * ROW_H + (VISIBLE - 1) as f32 * ROW_GAP))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);

        let mut ix = 0usize;
        if let Some(raw) = self.typed_path.clone() {
            list = list.child(self.render_row(ix, L::FolderOpen, format!("{} {raw}", crate::t!("Git:")), None, "Enter".into(), &p, cx));
            ix += 1;
        }
        let rows = self.rows.clone();
        for e in rows {
            let icon = match (e.origin, e.is_dir) {
                (Origin::OpenRustyFiles, _) => L::FolderOpen,
                (Origin::OpenExplorer, _) => L::AppWindow,
                (Origin::Bookmark, _) => L::Bookmark,
                (Origin::Recent, _) => L::Clock,
                (Origin::Indexed, true) => L::Folder,
                (Origin::Indexed, false) => L::File,
            };
            let detail = if e.is_dir {
                e.path.to_string_lossy().into_owned()
            } else {
                e.path.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
            };
            list = list.child(self.render_row(ix, icon, e.name, e.origin.tag(), detail, &p, cx));
            ix += 1;
        }
        let total = self.row_count();
        let scrolls = total > VISIBLE;

        let hint_text = match self.hint {
            IndexHint::Building => Some(crate::t!("File index is building — showing open, bookmarked and recent folders")),
            IndexHint::Off => Some(crate::t!("Enable the file index in Settings to search all drives")),
            IndexHint::Ready => None,
        };
        let footer_tip = if self.mode == JumpMode::PickerFolder {
            crate::t!("Enter: Go to folder  ·  Esc: Close")
        } else {
            crate::t!("Enter: Go / Open  ·  Ctrl+Enter: Show in folder  ·  Esc: Close")
        };

        div()
            .id("quick-jump-scrim")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(hsla(0., 0., 0., 0.25))
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(QuickJumpEvent::Dismiss)))
            .child(
                v_flex()
                    .id("quick-jump")
                    .absolute()
                    .top(px(64.))
                    .left(relative(0.5))
                    .ml(px(-310.))
                    .w(px(620.))
                    .p_2()
                    .gap_2()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                        let n = this.row_count();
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
                            "enter" if ev.keystroke.modifiers.control => {
                                cx.stop_propagation();
                                this.activate_selected(true, cx);
                            }
                            "escape" => {
                                cx.stop_propagation();
                                cx.emit(QuickJumpEvent::Dismiss);
                            }
                            _ => {}
                        }
                    }))
                    .child(crate::text_menu::palette_input(&self.input, &p, L::Search))
                    .child(div().relative().child(list).when(scrolls, |d| {
                        d.child(
                            Scrollbar::vertical("quick-jump-scrollbar", &self.scroll, ScrollbarMode::Always),
                        )
                    }))
                    .when(total == 0, |d| {
                        d.child(div().p_3().text_sm().text_color(p.text_secondary).child(crate::t!("No matching folders or files")))
                    })
                    .child(
                        h_flex()
                            .px_2()
                            .pt_1()
                            .border_t_1()
                            .border_color(p.divider)
                            .justify_between()
                            .gap_2()
                            .text_xs()
                            .text_color(p.text_tertiary)
                            .child(footer_tip)
                            .when_some(hint_text, |d, h| d.child(div().overflow_hidden().text_ellipsis().whitespace_nowrap().child(h))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    // not `super::*`: gpui's `test` macro would shadow the built-in one
    use super::{Entry, JumpMode, Origin, index_search_token, local_bookmarks, merge_rows, path_key};
    use crate::bookmarks::Bookmark;
    use std::path::{Path, PathBuf};

    fn dir(p: &str, origin: Origin) -> Entry {
        Entry::folder(PathBuf::from(p), origin)
    }

    fn file(p: &str) -> Entry {
        Entry::from_disk(PathBuf::from(p), false)
    }

    #[test]
    fn empty_query_prioritizes_open_folders_skips_current_and_deduplicates() {
        let locals = vec![
            dir(r"C:\Work\Current", Origin::OpenRustyFiles),
            dir(r"D:\Projects\App", Origin::OpenRustyFiles),
            dir(r"d:\projects\app\", Origin::OpenExplorer),
            dir(r"E:\Docs", Origin::OpenExplorer),
            dir(r"C:\Work\Current\", Origin::Recent),
            dir(r"C:\Users\me\Downloads", Origin::Recent),
        ];
        let (typed, rows) = merge_rows(JumpMode::PickerSave, Some(Path::new(r"C:\Work\Current")), "", &locals, &[]);
        assert!(typed.is_none());
        let paths: Vec<_> = rows.iter().map(|r| (r.path.to_string_lossy().into_owned(), r.origin)).collect();
        assert_eq!(
            paths,
            vec![
                (r"D:\Projects\App".to_string(), Origin::OpenRustyFiles),
                (r"E:\Docs".to_string(), Origin::OpenExplorer),
                (r"C:\Users\me\Downloads".to_string(), Origin::Recent),
            ]
        );
    }

    #[test]
    fn multi_word_query_matches_across_parent_path_and_name() {
        let indexed = vec![
            file(r"C:\AI\rustyfiles\crates\rf-app\src\picker.rs"),
            file(r"C:\Other\picker.rs"),
            dir(r"C:\AI\rustyfiles\outputs", Origin::Indexed),
        ];
        let (_, rows) = merge_rows(JumpMode::PickerOpen, None, "rusty picker", &[], &indexed);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, PathBuf::from(r"C:\AI\rustyfiles\crates\rf-app\src\picker.rs"));
    }

    #[test]
    fn save_mode_prefers_folders_and_folder_mode_drops_files() {
        let indexed = vec![
            file(r"C:\Work\report.pdf"),
            dir(r"C:\Work\reports", Origin::Indexed),
        ];
        let (_, save_rows) = merge_rows(JumpMode::PickerSave, None, "report", &[], &indexed);
        assert_eq!(save_rows.len(), 2);
        assert!(save_rows[0].is_dir, "Save mode should rank destination folders above files");

        let (_, folder_rows) = merge_rows(JumpMode::PickerFolder, None, "report", &[], &indexed);
        assert_eq!(folder_rows.len(), 1);
        assert!(folder_rows[0].is_dir);
    }

    #[test]
    fn index_token_picks_longest_word_and_prefers_leaf_on_tie() {
        assert_eq!(index_search_token("ai picker").as_deref(), Some("picker"));
        assert_eq!(index_search_token("work docs").as_deref(), Some("docs"));
        assert_eq!(index_search_token("  rustyfiles  ").as_deref(), Some("rustyfiles"));
        assert_eq!(index_search_token("   "), None);
    }

    #[test]
    fn local_bookmarks_flattens_nested_and_skips_urls() {
        let bms = vec![
            Bookmark::Link { name: "Web".into(), target: "https://example.com".into() },
            Bookmark::Link { name: "Work".into(), target: r"D:\Work".into() },
            Bookmark::Folder {
                name: "Group".into(),
                children: vec![Bookmark::Link { name: "".into(), target: r"\\nas\share".into() }],
            },
        ];
        let got = local_bookmarks(&bms);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].path, PathBuf::from(r"D:\Work"));
        assert_eq!(got[1].path, PathBuf::from(r"\\nas\share"));
    }

    #[test]
    fn exact_name_and_shallower_path_rank_first() {
        let indexed = vec![
            file(r"C:\AI\rustyfiles\target\debug\rustyfiles_dialog.dll"),
            dir(r"C:\AI\rustyfiles", Origin::Indexed),
        ];
        let (_, rows) = merge_rows(JumpMode::PickerOpen, None, "rustyfiles", &[], &indexed);
        assert_eq!(rows[0].path, PathBuf::from(r"C:\AI\rustyfiles"));
    }

    #[test]
    fn path_key_preserves_drive_root_and_strips_other_trailing_separators() {
        assert_eq!(path_key(Path::new(r"C:\")), r"c:\");
        assert_eq!(path_key(Path::new(r"C:\Foo\")), r"c:\foo");
        assert_eq!(path_key(Path::new(r"c:\foo")), r"c:\foo");
    }
}
