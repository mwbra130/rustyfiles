//! Bulk rename dialog card (Files' "Bulk rename", improved): find & replace (plain/regex),
//! pattern with counter, case change, prefix/suffix, or each name typed by hand. Live preview with conflict highlighting;
//! Apply is disabled while any conflict exists. Renames run on a background thread using a
//! swap-safe two-phase scheme (`rf_core::rename::plan`).
//!
//! [`open`] makes it, over a window; subscribe to [`BulkRenameEvent::Close`]. Without glass the view is only the 720x520 card and the
//! caller lays it over its window. On HyperGlass it is a window of its own, as the dialogs of `prompt.rs` are: glass lies behind a
//! whole window, so a card drawn inside one can only be a plain card.
#![allow(dead_code)]

use crate::t;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use rf_ui::input::{InputEvent, InputState, NextField, PreviousField};
use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_core::rename::{self, CaseKind, Mode, RenameError, RenameItem, RenameSpec};
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::theme::{self, Palette};

pub enum BulkRenameEvent {
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Find,
    Pattern,
    Case,
    Affix,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabFocus {
    Find,
    Pattern,
    Dialog,
    Prefix,
    FirstName,
}

fn tab_focus_target(tab: Tab) -> TabFocus {
    match tab {
        Tab::Find => TabFocus::Find,
        Tab::Pattern => TabFocus::Pattern,
        Tab::Case => TabFocus::Dialog,
        Tab::Affix => TabFocus::Prefix,
        Tab::Manual => TabFocus::FirstName,
    }
}

/// What a row of the Manual tab starts with: the name, without its extension unless that is renamed too.
fn shown_name(item: &RenameItem, include_ext: bool) -> &str {
    if include_ext { &item.name } else { rename::split_ext(&item.name, item.is_dir).0 }
}

/// A typed name after "Rename the extension too" was turned on (`include_ext`) or off: the item's own extension comes to its end, or the
/// extension leaves it. What was typed before it stays.
fn retyped(item: &RenameItem, typed: &str, include_ext: bool) -> String {
    if include_ext { format!("{typed}{}", rename::split_ext(&item.name, item.is_dir).1) } else { rename::split_ext(typed, item.is_dir).0.to_string() }
}

/// The row Tab, Shift+Tab or Enter goes to from row `i` of `n`; past the end it begins again.
fn next_row(i: usize, n: usize, back: bool) -> usize {
    if back { (i + n - 1) % n } else { (i + 1) % n }
}

/// The page's size, as a card and as a window; wider for long names ([`card_width`]).
const CARD_W: f32 = 720.;
const CARD_H: f32 = 520.;
/// What a row holds beside its two names (margins, arrow, a box's edges), with room for the few letters a new name adds.
const ROW_ROOM: f32 = 140.;
/// What stays free beside the page.
const CARD_MARGIN: f32 = 48.;

/// The page's width when the longest name is `name_w` wide and `free` is there for it: both names of a row are read whole when they
/// fit (issue 7765), and it is never narrower than [`CARD_W`].
fn card_width(name_w: f32, free: f32) -> f32 {
    (2. * name_w + ROW_ROOM).ceil().min(free - CARD_MARGIN).max(CARD_W)
}

/// The width of the longest of `names` in the list. Only the few with the most letters are measured: a selection can hold thousands.
fn longest_name(names: &[String], window: &Window, cx: &App) -> f32 {
    let mut style = window.text_style();
    style.font_family = cx.global::<rf_ui::Theme>().font_family.clone();
    style.font_weight = FontWeight::MEDIUM;
    let text_sm = window.rem_size() * 0.875;
    longest_eight(names).iter().map(|n| f32::from(window.text_system().layout_line(n.as_str(), text_sm, &[style.to_run(n.len())], None).width)).fold(0., f32::max)
}

/// The eight names with the most letters, longest first, ties in list order: kept as the names are
/// read instead of sorting all of them to measure eight. Pure.
fn longest_eight(names: &[String]) -> Vec<&String> {
    let mut longest: Vec<(usize, &String)> = Vec::with_capacity(9);
    for name in names {
        let len = name.chars().count();
        if longest.len() < 8 || len > longest.last().unwrap().0 {
            let at = longest.partition_point(|(kept, _)| *kept >= len);
            longest.insert(at, (len, name));
            longest.truncate(8);
        }
    }
    longest.into_iter().map(|(_, name)| name).collect()
}

pub struct BulkRename {
    dir: PathBuf,
    names: Vec<String>,
    /// The width of the longest name ([`longest_name`]).
    name_w: f32,
    items: Vec<RenameItem>,
    /// Lowercase sibling names for the collision check, built once when they are read and
    /// shared with every recompute (a keystroke used to clone and re-lowercase them all).
    siblings: Arc<HashSet<String>>,
    tab: Tab,
    find: Entity<InputState>,
    replace: Entity<InputState>,
    pattern: Entity<InputState>,
    start: Entity<InputState>,
    step: Entity<InputState>,
    prefix: Entity<InputState>,
    suffix: Entity<InputState>,
    /// The Manual tab (issue 7318): what was typed, by row (none: the name stays), and the boxes of the rows that were in sight. A box is
    /// made when its row is first drawn, so a selection of thousands costs only the rows looked at.
    typed: HashMap<usize, String>,
    fields: HashMap<usize, (Entity<InputState>, Subscription)>,
    list_scroll: UniformListScrollHandle,
    case_insensitive: bool,
    regex: bool,
    include_ext: bool,
    case_kind: CaseKind,
    results: Vec<Result<String, RenameError>>,
    meta_ready: bool,
    applying: bool,
    errors: Vec<String>,
    _subs: Vec<Subscription>,
    _task: Option<Task<()>>,
    /// The popup material it stands on when it is a window of its own (`None`: the card inside the caller's window).
    surface: Option<rf_ui::look::Popup>,
    glass: Option<crate::glass_watch::PopupGlass>,
    _glass_watch: Option<Task<()>>,
    /// Keeps Escape working when a tab has no text input (e.g. Letter case) — issue 6790.
    focus: FocusHandle,
    /// First focusable control on the Letter case tab so Tab from the dialog reaches it (issue 6790).
    case_focus: FocusHandle,
}

impl EventEmitter<BulkRenameEvent> for BulkRename {}

pub(crate) fn can_bulk_rename(paths: &[PathBuf]) -> bool {
    let Some(dir) = paths.first().and_then(|p| p.parent()).filter(|d| !d.as_os_str().is_empty()) else {
        return false;
    };
    paths.len() >= 2
        && !rf_win::ftp::is_remote(dir)
        && !crate::archive_view::is_browsable_path_by_name(dir)
        && paths.iter().all(|p| p.parent() == Some(dir))
}

/// Opens the page for `paths` over `window`: as a window of its own on the same glass when `window` shows HyperGlass (its handle comes
/// back too, and the caller only dims itself), else as a card for the caller to lay over itself.
pub fn open(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) -> (Entity<BulkRename>, Option<AnyWindowHandle>) {
    let owner_hwnd = crate::look::window::hwnd_of(window);
    if crate::settings::glass_available() && crate::glass::shown(owner_hwnd) {
        match open_windowed(paths.clone(), owner_hwnd, window, cx) {
            Ok((view, handle)) => return (view, Some(handle)),
            Err(e) => log::warn!("bulk rename window: {e:#}"),
        }
    }
    (cx.new(|cx| BulkRename::new(paths, window, cx)), None)
}

fn open_windowed(paths: Vec<PathBuf>, owner_hwnd: isize, window: &mut Window, cx: &mut App) -> anyhow::Result<(Entity<BulkRename>, AnyWindowHandle)> {
    let names: Vec<String> = paths.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    let free = window.display(cx).map_or(window.bounds().size.width, |d| d.visible_bounds().size.width);
    let width = card_width(longest_name(&names, window, cx), free.into());
    let origin = crate::prompt::origin_in_sight(width, CARD_H, window, cx);
    let dark = Palette::for_window(window).dark;
    let surface = theme::popup(cx, true, false);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(width), px(CARD_H))))),
        display_id: window.display(cx).map(|d| d.id()),
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: surface.background(false),
        ..Default::default()
    };
    let handle = cx.open_window_sync(options, move |w, cx| {
        let hwnd = theme::style_popup(w, cx, dark, false);
        rf_win::window::set_owner(hwnd, owner_hwnd);
        crate::glass::keep_out_of_capture(hwnd);
        let view = cx.new(|cx| {
            let mut v = BulkRename::new(paths, w, cx);
            v.surface = Some(surface);
            if surface.glass() {
                v.glass = Some(crate::glass_watch::PopupGlass::start_panel(hwnd, dark));
                v._glass_watch = Some(crate::glass_watch::watch(cx, |b: &mut BulkRename| b.glass.as_mut()));
            }
            v
        });
        // (Alt+F4 is Cancel: the window under it takes its veil off)
        let closing = view.downgrade();
        w.on_window_should_close(cx, move |_, cx| {
            let _ = closing.update(cx, |_, cx| cx.emit(BulkRenameEvent::Close));
            true
        });
        rf_win::window::bring_to_front(hwnd);
        view
    })?;
    let view = handle.entity(cx)?;
    Ok((view, handle.into()))
}

impl BulkRename {
    pub fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dir = paths.first().and_then(|p| p.parent()).map(|p| p.to_path_buf()).unwrap_or_default();
        // Names are known immediately; metadata (dates) and siblings (conflict checks) are read
        // in the background so opening the dialog never touches the disk on the UI thread.
        let names: Vec<String> =
            paths.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let items: Vec<RenameItem> = names.iter().map(|n| RenameItem::new(n.clone(), false, 0)).collect();
        let siblings: Arc<HashSet<String>> = Arc::default();
        let (paths2, dir2, names2) = (paths.clone(), dir.clone(), names.clone());
        let meta = cx.background_spawn(async move {
            let items: Vec<RenameItem> = paths2
                .iter()
                .zip(&names2)
                .map(|(p, name)| {
                    let ms_of = |t: std::io::Result<std::time::SystemTime>| {
                        t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0)
                    };
                    let (is_dir, ms, created) = std::fs::metadata(p).map(|m| (m.is_dir(), ms_of(m.modified()), ms_of(m.created()))).unwrap_or((false, 0, 0));
                    RenameItem::new(name.clone(), is_dir, ms).with_created(created)
                })
                .collect();
            let batch: HashSet<String> = names2.iter().map(|n| n.to_lowercase()).collect();
            let siblings: Arc<HashSet<String>> = Arc::new(
                std::fs::read_dir(&dir2)
                    .map(|rd| {
                        rd.flatten()
                            .filter_map(|e| {
                                let k = e.file_name().to_string_lossy().to_lowercase();
                                (!batch.contains(&k)).then_some(k)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            (items, siblings)
        });
        cx.spawn(async move |this, cx| {
            let (items, siblings) = meta.await;
            let _ = this.update(cx, |b, cx| {
                b.items = items;
                b.siblings = siblings;
                b.meta_ready = true;
                b.recompute(cx);
            });
        })
        .detach();

        let mk = |window: &mut Window, cx: &mut Context<Self>, ph: &'static str, val: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(ph).default_value(val))
        };
        let find = mk(window, cx, t!("Aranacak metin"), "");
        let replace = mk(window, cx, t!("Yerine yazılacak"), "");
        let pattern = mk(window, cx, t!("Tatil_{n:03}"), "{name}_{n:02}");
        let start = mk(window, cx, "1", "1");
        let step = mk(window, cx, "1", "1");
        let prefix = mk(window, cx, t!("Önek"), "");
        let suffix = mk(window, cx, t!("Sonek"), "");

        let mut subs = Vec::new();
        for input in [&find, &replace, &pattern, &start, &step, &prefix, &suffix] {
            subs.push(cx.subscribe_in(input, window, |this, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::Change => this.recompute(cx),
                // Enter is the Rename button, as in File Explorer's F2 (Discord, 2026-12-25); `apply` checks what the button does
                InputEvent::PressEnter { .. } => this.apply(cx),
                _ => {}
            }));
        }
        find.update(cx, |s, cx| s.focus(window, cx));

        let mut this = Self {
            dir,
            name_w: longest_name(&names, window, cx),
            names,
            items,
            siblings,
            tab: Tab::Find,
            find,
            replace,
            pattern,
            start,
            step,
            prefix,
            suffix,
            typed: HashMap::new(),
            fields: HashMap::new(),
            list_scroll: UniformListScrollHandle::new(),
            case_insensitive: true,
            regex: false,
            include_ext: false,
            case_kind: CaseKind::Lower,
            results: Vec::new(),
            meta_ready: false,
            applying: false,
            errors: Vec::new(),
            _subs: subs,
            _task: None,
            surface: None,
            glass: None,
            _glass_watch: None,
            focus: cx.focus_handle(),
            case_focus: cx.focus_handle().tab_stop(true),
        };
        this.recompute(cx);
        this
    }

    /// The box of row `i` in the Manual tab.
    fn name_field(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some((input, _)) = self.fields.get(&i) {
            return input.clone();
        }
        let text = self.typed.get(&i).cloned().unwrap_or_else(|| shown_name(&self.items[i], self.include_ext).to_string());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let sub = cx.subscribe_in(&input, window, move |this, input, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                if text == shown_name(&this.items[i], this.include_ext) {
                    this.typed.remove(&i);
                } else {
                    this.typed.insert(i, text);
                }
                this.recompute(cx);
            }
            // Enter goes down the list here, as the next name is what comes after this one; Ctrl+Enter is the Rename button
            InputEvent::PressEnter { secondary: true, .. } => this.apply(cx),
            InputEvent::PressEnter { shift, .. } => this.focus_name(next_row(i, this.names.len(), *shift), window, cx),
            _ => {}
        });
        self.fields.insert(i, (input.clone(), sub));
        input
    }

    /// Goes to row `i` of the Manual tab with its name selected (not the extension, as F2 does).
    fn focus_name(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.name_field(i, window, cx);
        let is_dir = self.items[i].is_dir;
        self.list_scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        input.update(cx, |s, cx| {
            let text = s.value();
            let end = if self.include_ext { rename::split_ext(&text, is_dir).0.len() } else { text.len() };
            s.focus(window, cx);
            s.set_selected_range(0..end, cx);
        });
        cx.notify();
    }

    /// Tab and Shift+Tab in a name go to the row below and above. The next row may not be drawn yet, and then the window does not know it
    /// as the next stop. Everywhere else they do what they always do.
    fn tab_name(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        match self.focused_name(window, cx).filter(|_| self.tab == Tab::Manual) {
            Some(i) => self.focus_name(next_row(i, self.names.len(), back), window, cx),
            None => cx.propagate(),
        }
    }

    fn focused_name(&self, window: &Window, cx: &App) -> Option<usize> {
        self.fields.iter().find(|(_, (input, _))| input.focus_handle(cx).is_focused(window)).map(|(i, _)| *i)
    }

    /// Writes the names the boxes should hold into them, after all of them changed at once.
    fn refill_names(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (i, (input, _)) in &self.fields {
            let text = self.typed.get(i).cloned().unwrap_or_else(|| shown_name(&self.items[*i], self.include_ext).to_string());
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        self.recompute(cx);
    }

    fn focus_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        match tab_focus_target(tab) {
            TabFocus::Find => self.find.update(cx, |s, cx| s.focus(window, cx)),
            TabFocus::Pattern => self.pattern.update(cx, |s, cx| s.focus(window, cx)),
            TabFocus::Prefix => self.prefix.update(cx, |s, cx| s.focus(window, cx)),
            // (until the disk has said which items are folders, the names are only shown: a folder's dot begins no extension)
            TabFocus::FirstName if self.meta_ready => self.focus_name(0, window, cx),
            TabFocus::Dialog | TabFocus::FirstName => self.focus.focus(window, cx),
        }
    }

    fn spec(&self, cx: &App) -> RenameSpec {
        let text = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let num = |e: &Entity<InputState>| text(e).trim().parse::<i64>().unwrap_or(1);
        let mode = match self.tab {
            Tab::Find => Mode::FindReplace {
                find: text(&self.find),
                replace: text(&self.replace),
                case_insensitive: self.case_insensitive,
                regex: self.regex,
            },
            Tab::Pattern => Mode::Pattern { pattern: text(&self.pattern), start: num(&self.start), step: num(&self.step) },
            Tab::Case => Mode::Case(self.case_kind),
            Tab::Affix => Mode::PrefixSuffix { prefix: text(&self.prefix), suffix: text(&self.suffix) },
            Tab::Manual => Mode::Names((0..self.items.len()).map(|i| self.typed.get(&i).cloned()).collect()),
        };
        RenameSpec { mode, include_ext: self.include_ext, existing: self.siblings.clone() }
    }

    fn recompute(&mut self, cx: &mut Context<Self>) {
        let spec = self.spec(cx);
        self.results = rename::compute(&self.items, &spec);
        cx.notify();
    }

    fn conflicts(&self) -> usize {
        self.results.iter().filter(|r| r.is_err()).count()
    }

    fn changed(&self) -> usize {
        self.results.iter().zip(&self.names).filter(|(r, n)| matches!(r, Ok(new) if new != *n)).count()
    }

    fn can_apply(&self) -> bool {
        self.meta_ready && !self.applying && self.errors.is_empty() && self.conflicts() == 0 && self.changed() > 0
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if !self.can_apply() {
            return;
        }
        let pairs: Vec<(String, String)> = self
            .names
            .iter()
            .zip(&self.results)
            .filter_map(|(o, r)| r.as_ref().ok().map(|n| (o.clone(), n.clone())))
            .collect();
        let dir = self.dir.clone();
        self.applying = true;
        let work = cx.background_spawn(async move { run_plan(&dir, &pairs) });
        self._task = Some(cx.spawn(async move |this, cx| {
            let (done, errors) = work.await;
            let _ = cx.update(|cx| {
                crate::tags::renamed(cx, &done);
                crate::places::pins_follow_batch(cx, &done);
            });
            let _ = this.update(cx, |v, cx| {
                v.applying = false;
                if errors.is_empty() {
                    cx.emit(BulkRenameEvent::Close);
                } else {
                    v.errors = errors;
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

/// Renames the batch and records it for Ctrl+Z; returns the (old, new) paths of what was renamed, for the tags and pins to follow, and one
/// message per failure.
pub(crate) fn run_plan(dir: &std::path::Path, pairs: &[(String, String)]) -> (Vec<(PathBuf, PathBuf)>, Vec<String>) {
    let (done, errors) = rename_all(dir, pairs);
    let paths = in_folder(dir, &done);
    if !done.is_empty() {
        crate::undo::push(crate::undo::UndoOp::RenamedAll { dir: dir.to_path_buf(), pairs: done });
    }
    (paths, errors)
}

/// The renames of a batch in `dir` as whole paths.
pub(crate) fn in_folder(dir: &std::path::Path, pairs: &[(String, String)]) -> Vec<(PathBuf, PathBuf)> {
    pairs.iter().map(|(old, new)| (dir.join(old), dir.join(new))).collect()
}

/// Executes the swap-safe plan without recording it (undo and redo of a batch run it too); returns the (old, new) pairs that were
/// renamed and one message per failure.
pub(crate) fn rename_all(dir: &std::path::Path, pairs: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
    let pid = std::process::id();
    let tmp = |i: usize| {
        let mut n = 0;
        loop {
            let name = format!("~rf{pid}_{i}_{n}.tmp");
            if !dir.join(&name).exists() {
                return name;
            }
            n += 1;
        }
    };
    let temps = std::cell::RefCell::new(std::collections::HashMap::<usize, String>::new());
    let (straight, circles) = rows_and_circles(pairs);
    let steps = rename::plan(&circles, |i| temps.borrow_mut().entry(i).or_insert_with(|| tmp(i)).clone());
    let temp_names: HashSet<String> = temps.borrow().values().cloned().collect();
    let mut orig_of_tmp = std::collections::HashMap::<String, String>::new();
    for s in &steps {
        if temp_names.contains(&s.to) {
            orig_of_tmp.insert(s.to.clone(), s.from.clone());
        }
    }
    let (mut done, mut errors) = (Vec::new(), Vec::new());
    let mut dead: HashSet<String> = HashSet::new(); // temp names that never got created
    let mut run = |s: rename::Step, dead: &mut HashSet<String>| {
        if let Err(e) = rf_win::fileops::rename_no_replace(&dir.join(&s.from), &dir.join(&s.to)) {
            let shown = orig_of_tmp.get(&s.from).unwrap_or(&s.from);
            errors.push(format!("{shown} → {}: {e}", s.to));
            if orig_of_tmp.contains_key(&s.to) {
                dead.insert(s.to.clone());
            } else if let Some(orig) = orig_of_tmp.get(&s.from) {
                // moving back in failed: put the file back under its original name without replacing anything
                if let Err(re) = rf_win::fileops::rename_no_replace(&dir.join(&s.from), &dir.join(orig)) {
                    errors.push(format!("{orig} (kept as {}): {re}", s.from));
                }
            }
        } else if !temp_names.contains(&s.to) {
            let from = orig_of_tmp.get(&s.from).cloned().unwrap_or_else(|| s.from.clone());
            done.push((from, s.to));
        }
    };
    let (mut moves_in, first): (Vec<_>, Vec<_>) = steps.into_iter().partition(|s| temp_names.contains(&s.from));
    for s in straight.into_iter().chain(first) {
        run(s, &mut dead);
    }
    moves_in.retain(|s| !dead.contains(&s.from));
    for s in targets_first(moves_in, &orig_of_tmp) {
        run(s, &mut dead);
    }
    (done, errors)
}

/// A batch in the order that needs no temporary names: each file after the one whose name it takes. Second, what cannot do without:
/// files that swap names in a circle (and a name whose letters only change case, which `rename::plan` does in one step).
///
/// WHY: the whole row of 001 to 500 going up by one went through temporary names, and closing the program or a power cut in the middle
/// left files called `~rf….tmp`. Now every file has its old name or its new one at any moment.
#[allow(clippy::type_complexity)]
fn rows_and_circles(pairs: &[(String, String)]) -> (Vec<rename::Step>, Vec<(String, String)>) {
    let pairs: Vec<&(String, String)> = pairs.iter().filter(|(old, new)| old != new).collect();
    let owner: std::collections::HashMap<String, usize> = pairs.iter().enumerate().map(|(i, (old, _))| (old.to_lowercase(), i)).collect();
    let mut seen = vec![false; pairs.len()];
    let (mut rows, mut circles) = (Vec::new(), Vec::new());
    for i in 0..pairs.len() {
        if seen[i] {
            continue;
        }
        let (mut chain, mut at) = (Vec::new(), Some(i));
        while let Some(k) = at.filter(|&k| !seen[k]) {
            seen[k] = true;
            chain.push(k);
            at = owner.get(&pairs[k].1.to_lowercase()).copied();
        }
        if at == Some(i) {
            circles.extend(chain.into_iter().map(|k| pairs[k].clone()));
        } else {
            rows.extend(chain.into_iter().rev().map(|k| rename::Step { from: pairs[k].0.clone(), to: pairs[k].1.clone() }));
        }
    }
    (rows, circles)
}

/// The moves out of the temporary names (`orig`: temporary name to old name), each after the one that has to leave its target free.
///
/// WHY: 1, 2 and 3 change names in a circle, and 3 is held open in another program: 2 cannot become 3 and has to go back to its old
/// name. In the batch's own order 1 had that name by then, and 2 was left under its temporary one. Now 2 goes first, and what
/// cannot move finds its old name free. (When all of them are out, any can be the first.)
fn targets_first(moves: Vec<rename::Step>, orig: &std::collections::HashMap<String, String>) -> Vec<rename::Step> {
    let owner: std::collections::HashMap<String, usize> = moves.iter().enumerate().filter_map(|(i, s)| Some((orig.get(&s.from)?.to_lowercase(), i))).collect();
    let mut seen = vec![false; moves.len()];
    let mut order = Vec::with_capacity(moves.len());
    for i in 0..moves.len() {
        let (mut chain, mut at) = (Vec::new(), Some(i));
        while let Some(k) = at.filter(|&k| !seen[k]) {
            seen[k] = true;
            chain.push(k);
            at = owner.get(&moves[k].to.to_lowercase()).copied();
        }
        order.extend(chain.into_iter().rev());
    }
    let mut moves: Vec<Option<rename::Step>> = moves.into_iter().map(Some).collect();
    order.into_iter().filter_map(|k| moves[k].take()).collect()
}

fn checkbox(id: &'static str, label: &'static str, on: bool, p: &Palette) -> Stateful<Div> {
    rf_ui::a11y::checkbox(h_flex().id(id), label, on)
        .gap_2()
        .items_center()
        .cursor_pointer()
        .text_sm()
        .child(
            div()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(if on { p.accent } else { p.text_tertiary })
                .when(on, |d| d.bg(p.accent))
                .when(on, |d| d.child(Icon::new(L::Check).size(icon::XS).text_color(p.accent_text))),
        )
        .child(label)
}

fn chip(id: impl Into<ElementId>, label: &'static str, on: bool, p: &Palette) -> Stateful<Div> {
    rf_ui::a11y::toggle_button(div().id(id), label, on)
        .px_3()
        .py_1()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .cursor_pointer()
        .when(on, |d| d.bg(p.card_bg).text_color(p.text).shadow_sm())
        .when(!on, |d| d.text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
        .child(label)
}

fn button(id: &'static str, label: &'static str, primary: bool, enabled: bool, p: &Palette) -> Stateful<Div> {
    rf_ui::a11y::button(div().id(id), label)
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).border_2().border_color(transparent_black()))
        .when(!primary, |d| d.bg(p.hover))
        .when(enabled && primary, |d| d.cursor_pointer().hover(|s| p.dialog_primary_hover(s)).active(|s| s.bg(p.dialog_colored_button(p.accent, true))))
        .when(enabled && !primary, |d| d.cursor_pointer().hover(|s| s.bg(p.dialog_button_hover())).active(|s| s.bg(p.dialog_button_pressed())))
        .when(!enabled, |d| d.opacity(0.45))
        .child(label)
}

fn field(label: &'static str, input: &Entity<InputState>, p: &Palette) -> Div {
    v_flex()
        .gap_1()
        .flex_1()
        .min_w_0()
        .child(div().text_xs().text_color(p.text_secondary).child(label))
        .child(crate::text_menu::input(input))
}

impl Render for BulkRename {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let conflicts = self.conflicts();
        let changed = self.changed();
        let can_apply = self.can_apply();
        let has_errors = !self.errors.is_empty();

        let header = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.divider)
            .child(Icon::new(L::List).size(icon::LG).text_color(p.text_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Toplu yeniden adlandır")))
                    .child(div().text_xs().text_color(p.text_secondary).child(crate::i18n::items(self.names.len()))),
            )
            .child(
                rf_ui::a11y::button(div().id("br-close"), t!("Kapat"))
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_SM)
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .child(Icon::new(L::X).size(icon::SM))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BulkRenameEvent::Close))),
            );

        // Mode segmented control
        let tabs = [(Tab::Find, t!("Bul ve değiştir")), (Tab::Pattern, t!("Desen")), (Tab::Case, t!("Büyük/küçük harf")), (Tab::Affix, t!("Önek/sonek")), (Tab::Manual, t!("Elle"))];
        let mut seg = h_flex().p_0p5().gap_0p5().rounded(theme::RADIUS).bg(p.hover);
        for (i, (t, label)) in tabs.into_iter().enumerate() {
            seg = seg.child(chip(("br-tab", i), label, self.tab == t, &p).on_click(cx.listener(move |this, _, window, cx| {
                this.tab = t;
                this.focus_tab(t, window, cx);
                this.recompute(cx);
            })));
        }

        let controls: AnyElement = match self.tab {
            Tab::Find => v_flex()
                .gap_2()
                .child(h_flex().gap_3().child(field(t!("Bul"), &self.find, &p)).child(field(t!("Değiştir"), &self.replace, &p)))
                .child(
                    h_flex()
                        .gap_4()
                        .child(checkbox("br-ci", t!("Büyük/küçük harfe duyarsız"), self.case_insensitive, &p).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.case_insensitive = !this.case_insensitive;
                                this.recompute(cx);
                            }),
                        ))
                        .child(checkbox("br-re", t!("Düzenli ifade (regex, $1 grupları)"), self.regex, &p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.regex = !this.regex;
                                this.recompute(cx);
                            },
                        ))),
                )
                .into_any_element(),
            Tab::Pattern => v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_3()
                        .child(field(t!("Desen"), &self.pattern, &p))
                        .child(div().w(px(80.)).child(field(t!("Başlangıç"), &self.start, &p)))
                        .child(div().w(px(80.)).child(field(t!("Adım"), &self.step, &p))),
                )
                // the parts a pattern is made of, one click each (issue 435: a number, today's date, the dates of the file)
                .child({
                    let mut row = h_flex().gap_1().flex_wrap().items_center().child(div().text_xs().text_color(p.text_secondary).mr_1().child(t!("Ekle:")));
                    for (i, (label, token)) in [
                        (t!("Sıra numarası"), "{n:02}"),
                        (t!("Özgün ad"), "{name}"),
                        (t!("Bugünün tarihi"), "{today}"),
                        (t!("Oluşturma tarihi"), "{created}"),
                        (t!("Değiştirme tarihi"), "{date}"),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        row = row.child(chip(("br-ins", i), label, false, &p).on_click(cx.listener(move |this, _, window, cx| {
                            this.pattern.update(cx, |s, cx| {
                                // (after something, with a "_" between unless it already ends with a separator)
                                let now = s.value().to_string();
                                let sep = if now.is_empty() || now.ends_with(['_', '-', ' ', '.', '(', '[']) { "" } else { "_" };
                                let v = format!("{now}{sep}{token}");
                                s.set_value(v, window, cx);
                            });
                            this.recompute(cx);
                        })));
                    }
                    row
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(t!("{n} sayaç ({n:03} sıfırla doldurur) · {name} özgün ad · {ext} uzantı · {date} değiştirme, {created} oluşturma, {today} bugünün tarihi (YYYY-AA-GG)")),
                )
                .into_any_element(),
            Tab::Case => {
                let mut row = h_flex().p_0p5().gap_0p5().rounded(theme::RADIUS).bg(p.hover).w_auto();
                for (i, (k, label)) in [(CaseKind::Lower, t!("küçük harf")), (CaseKind::Upper, t!("BÜYÜK HARF")), (CaseKind::Title, t!("Başlık Düzeni"))]
                    .into_iter()
                    .enumerate()
                {
                    row = row.child(
                        chip(("br-case", i), label, self.case_kind == k, &p)
                            .when(i == 0, |d| d.track_focus(&self.case_focus))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.case_kind = k;
                                this.recompute(cx);
                            })),
                    );
                }
                h_flex().child(row).into_any_element()
            }
            Tab::Affix => h_flex()
                .gap_3()
                .child(field(t!("Önek"), &self.prefix, &p))
                .child(field(t!("Sonek (uzantıdan önce)"), &self.suffix, &p))
                .into_any_element(),
            Tab::Manual => {
                let edited = !self.typed.is_empty();
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().text_xs().text_color(p.text_secondary).child(t!("Her yeni adı kendi satırına yazın. Tab veya Enter sonraki ada geçer, Ctrl+Enter uygular.")))
                    .child(button("br-reset", t!("Özgün adlara dön"), false, edited, &p).when(edited, |d| {
                        d.on_click(cx.listener(|this, _, window, cx| {
                            this.typed.clear();
                            this.refill_names(window, cx);
                        }))
                    }))
                    .into_any_element()
            }
        };

        let options = h_flex().items_center().child(
            checkbox("br-ext", t!("Uzantıyı da değiştir"), self.include_ext, &p).on_click(cx.listener(|this, _, window, cx| {
                this.include_ext = !this.include_ext;
                for (i, text) in this.typed.iter_mut() {
                    *text = retyped(&this.items[*i], text, this.include_ext);
                }
                let (items, include_ext) = (&this.items, this.include_ext);
                this.typed.retain(|i, text| text != shown_name(&items[*i], include_ext));
                this.refill_names(window, cx);
            })),
        );

        let top = v_flex().px_4().py_3().gap_3().child(h_flex().child(seg)).child(controls).child(options);

        let list_head = h_flex()
            .px_4()
            .py_1()
            .gap_2()
            .text_xs()
            .text_color(p.text_secondary)
            .border_t_1()
            .border_b_1()
            .border_color(p.divider)
            .child(div().flex_1().child(t!("Eski ad")))
            .child(div().w(px(16.)))
            .child(div().flex_1().child(t!("Yeni ad")));

        let n = self.names.len();
        let list = uniform_list(
            "br-rows",
            n,
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                let p = Palette::for_window(window);
                let by_hand = this.tab == Tab::Manual && this.meta_ready;
                // A box scrolled out of sight is not drawn and gets no keys, Escape neither: the page takes the focus (as in issue 6790).
                // (one row alone is the list measuring its height)
                if by_hand && range.len() > 1 && this.focused_name(window, cx).is_some_and(|i| !range.contains(&i)) {
                    let page = this.focus.clone();
                    window.defer(cx, move |window, cx| page.focus(window, cx));
                }
                range
                    .map(|i| {
                        let old = this.names[i].clone();
                        let (new_text, err, changed) = match &this.results[i] {
                            Ok(nn) => (nn.clone(), None, *nn != old),
                            Err(e) => (String::new(), Some(crate::i18n::td(&e.to_string())), false),
                        };
                        let bad = err.is_some();
                        let name_box = by_hand.then(|| {
                            let input = this.name_field(i, window, cx);
                            let focused = input.focus_handle(cx).is_focused(window);
                            let border = if bad { p.danger } else if focused { p.accent } else { p.border };
                            crate::text_menu::input(&input).filled(px(26.), p.hover).border_1().border_color(border)
                        });
                        h_flex()
                            .id(("br-row", i))
                            .w_full()
                            .h(px(if by_hand { 32. } else { 28. }))
                            .px_3()
                            .gap_2()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .text_sm()
                            .when(bad, |d| d.bg(p.danger.opacity(0.10)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_color(p.text_secondary)
                                    .child(old),
                            )
                            .child(Icon::new(L::ArrowRight).size(icon::SM).text_color(p.text_tertiary))
                            .child(match (name_box, err) {
                                // (the box stays beside what is wrong with it, or it could not be put right)
                                (Some(name_box), err) => h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(div().flex_1().min_w_0().child(name_box))
                                    .children(err.map(|e| {
                                        let tip: SharedString = e.clone().into();
                                        h_flex()
                                            .id(("br-why", i))
                                            .max_w(px(130.))
                                            .gap_1()
                                            .items_center()
                                            .text_xs()
                                            .text_color(p.danger)
                                            .tooltip(move |_, cx| rf_ui::tooltip::text(&tip, cx))
                                            .child(Icon::new(L::TriangleAlert).size(px(13.)))
                                            .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(e))
                                    }))
                                    .into_any_element(),
                                (None, Some(e)) => h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .items_center()
                                    .text_color(p.danger)
                                    .child(Icon::new(L::TriangleAlert).size(px(13.)))
                                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(e))
                                    .into_any_element(),
                                (None, None) => div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .when(changed, |d| d.text_color(p.text).font_weight(FontWeight::MEDIUM))
                                    .when(!changed, |d| d.text_color(p.text_tertiary))
                                    .child(new_text)
                                    .into_any_element(),
                            })
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .p_1p5();

        let status = if has_errors {
            format!("{} {}", crate::i18n::items(self.errors.len()), t!("yeniden adlandırılamadı"))
        } else if self.applying {
            t!("Uygulanıyor…").to_string()
        } else if conflicts > 0 {
            format!("{conflicts} {}", t!("çakışma var, düzeltmeden uygulanamaz"))
        } else {
            format!("{} {}", crate::i18n::items(changed), t!("değişecek"))
        };

        let about = format!("{}\n{status}", crate::i18n::items(self.names.len()));
        let footer = h_flex()
            .px_4()
            .py_3()
            .gap_2()
            .items_center()
            .border_t_1()
            .border_color(p.divider)
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(if conflicts > 0 || has_errors { p.danger } else { p.text_secondary })
                    .child(status),
            )
            .child(
                button("br-cancel", if has_errors { t!("Kapat") } else { t!("İptal") }, false, true, &p)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BulkRenameEvent::Close))),
            )
            .child(button("br-apply", t!("Uygula"), true, can_apply, &p).on_click(cx.listener(|this, _, _, cx| this.apply(cx))));

        let errors_box = has_errors.then(|| {
            v_flex()
                .max_h(px(90.))
                .overflow_hidden()
                .px_4()
                .py_2()
                .gap_0p5()
                .bg(p.danger.opacity(0.10))
                .text_xs()
                .text_color(p.danger)
                .children(self.errors.iter().take(6).map(|e| div().child(crate::i18n::td(e))))
        });

        rf_ui::a11y::dialog(v_flex().id("bulk-rename"), t!("Toplu yeniden adlandır"), Some(about.into()))
            .overflow_hidden()
            .map(|d| match self.surface {
                // (the window has the size, the round corners and the shadow)
                Some(surface) => d.size_full().bg(p.popup_fill(surface, self.glass.as_ref())),
                None => d.w(px(card_width(self.name_w, window.viewport_size().width.into()))).h(px(CARD_H)).rounded(px(12.)).bg(p.card_bg).border_1().border_color(p.border).shadow_lg(),
            })
            // (in the window of its own; the main window has the layer already)
            .children(self.surface.and_then(|_| rf_ui::wheel_pan::in_window(window, cx)))
            .text_color(p.text)
            .track_focus(&self.focus)
            // Escape leaves, as in every other dialog (the inputs keep their other keys; a text
            // menu open over an input takes the first Escape for itself). When focus sits on the
            // dialog itself (Letter case tab), Tab advances to the first control (issue 6790).
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && !ev.keystroke.modifiers.modified() && !crate::fluent_menu::is_open(cx) {
                    cx.stop_propagation();
                    cx.emit(BulkRenameEvent::Close);
                } else if ev.keystroke.key == "tab" && !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt && !ev.keystroke.modifiers.platform && !crate::fluent_menu::is_open(cx) {
                    if this.focus.is_focused(window) {
                        cx.stop_propagation();
                        if ev.keystroke.modifiers.shift {
                            window.focus_prev(cx);
                        } else {
                            window.focus_next(cx);
                        }
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &NextField, window, cx| this.tab_name(false, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousField, window, cx| this.tab_name(true, window, cx)))
            .child(header)
            .child(top)
            .child(list_head)
            .child(list)
            .children(errors_box)
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{CARD_W, Tab, TabFocus, can_bulk_rename, card_width, longest_eight, next_row, rename_all, retyped, shown_name, tab_focus_target};
    use rf_core::rename::RenameItem;

    /// Issue 7318: what a row of the Manual tab holds when the extension is renamed too, and when not.
    #[test]
    fn a_typed_name_keeps_up_with_the_extension_switch() {
        let (file, folder) = (RenameItem::new("a.b.jpg", false, 0), RenameItem::new("v1.2", true, 0));
        assert_eq!((shown_name(&file, false), shown_name(&file, true)), ("a.b", "a.b.jpg"));
        assert_eq!((shown_name(&folder, false), shown_name(&folder, true)), ("v1.2", "v1.2"));
        assert_eq!(retyped(&file, "beach 1.5", true), "beach 1.5.jpg");
        assert_eq!(retyped(&file, "beach 1.5.jpg", false), "beach 1.5");
        assert_eq!((retyped(&folder, "v1.3", true), retyped(&folder, "v1.3", false)), ("v1.3".to_string(), "v1.3".to_string()));
        assert_eq!((next_row(0, 3, false), next_row(2, 3, false), next_row(0, 3, true)), (1, 0, 2));
    }

    /// Issue 7765: long names were cut in a page that could not be made wider.
    #[test]
    fn the_page_is_as_wide_as_its_longest_name_needs() {
        assert_eq!(card_width(120., 1920.), CARD_W);
        assert_eq!(card_width(500., 1920.), 1140.);
        assert_eq!(card_width(1500., 1920.), 1872.);
        assert_eq!(card_width(500., 600.), CARD_W);
        let names: Vec<String> = ["a", "abcd", "ab", "abcde", "abc", "abcdef", "abcdefg", "abcdefgh", "abcdefghi", "abcdefghij", "abcdefghijk"]
            .iter().map(|n| n.to_string()).collect();
        let longest: Vec<&str> = longest_eight(&names).iter().map(|n| n.as_str()).collect();
        assert_eq!(longest, ["abcdefghijk", "abcdefghij", "abcdefghi", "abcdefgh", "abcdefg", "abcdef", "abcde", "abcd"]);
        assert!(longest_eight(&[]).is_empty());
    }

    #[test]
    fn switching_tabs_targets_the_first_input_or_the_dialog() {
        assert_eq!(tab_focus_target(Tab::Find), TabFocus::Find);
        assert_eq!(tab_focus_target(Tab::Pattern), TabFocus::Pattern);
        assert_eq!(tab_focus_target(Tab::Case), TabFocus::Dialog);
        assert_eq!(tab_focus_target(Tab::Affix), TabFocus::Prefix);
        assert_eq!(tab_focus_target(Tab::Manual), TabFocus::FirstName);
    }

    #[test]
    fn can_bulk_rename_requires_at_least_two_same_plain_parent_items() {
        assert!(!can_bulk_rename(&[]));
        assert!(!can_bulk_rename(&[PathBuf::from(r"C:\a\one.txt")]));
        assert!(can_bulk_rename(&[PathBuf::from(r"C:\a\one.txt"), PathBuf::from(r"C:\a\two.txt")]));
        assert!(!can_bulk_rename(&[PathBuf::from(r"C:\a\one.txt"), PathBuf::from(r"C:\b\two.txt")]));
        assert!(!can_bulk_rename(&[PathBuf::from("ftp://host/a/one.txt"), PathBuf::from("ftp://host/a/two.txt")]));
        assert!(!can_bulk_rename(&[PathBuf::from(r"C:\a\pack.zip\one.txt"), PathBuf::from(r"C:\a\pack.zip\two.txt")]));
    }

    /// Issue 5265: undone one file at a time, shifted numbers ran into the next file's name, and only the last 50 files came back.
    #[test]
    fn a_batch_of_shifted_numbers_goes_back_and_forth_whole() {
        let dir = std::env::temp_dir().join(format!("rf-bulkrename-undo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = |i: usize| format!("img {i:03}.jpg");
        for i in 1..=80 {
            std::fs::write(dir.join(name(i)), i.to_string()).unwrap();
        }
        // which file (by its text) each name holds
        let holds = |shift: usize| (1..=80).all(|i| std::fs::read_to_string(dir.join(name(i + shift))).is_ok_and(|t| t == i.to_string()));
        let pairs: Vec<_> = (1..=80).map(|i| (name(i), name(i + 1))).collect();

        let (done, errors) = rename_all(&dir, &pairs);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(done.len(), 80);
        assert!(holds(1));

        let (undone, errors) = rename_all(&dir, &crate::undo::reversed(&done));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(undone.len(), 80);
        assert!(holds(0));

        let (_, errors) = rename_all(&dir, &done);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(holds(1));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 80, "no temporary name is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only files that swap names in a circle need temporary ones: cut off anywhere, the others have their old name or their new one.
    #[test]
    fn a_row_of_renames_needs_no_temporary_names() {
        let pairs = |list: &[(&str, &str)]| list.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let (rows, circles) = super::rows_and_circles(&pairs(&[("1", "2"), ("2", "3"), ("x", "y"), ("B", "4"), ("3", "b"), ("same", "same")]));
        let rows: Vec<_> = rows.iter().map(|s| (s.from.as_str(), s.to.as_str())).collect();
        assert_eq!(rows, [("B", "4"), ("3", "b"), ("2", "3"), ("1", "2"), ("x", "y")]);
        assert!(circles.is_empty());
        let list = pairs(&[("a", "b"), ("1", "2"), ("b", "c"), ("c", "a"), ("n", "N")]);
        let (rows, circles) = super::rows_and_circles(&list);
        assert_eq!(rows.len(), 1);
        assert_eq!(circles, pairs(&[("a", "b"), ("b", "c"), ("c", "a"), ("n", "N")]));
    }

    /// With one file of a chain open in another program, the ones before it stay as they were and none is left under a temporary name.
    #[cfg(windows)]
    #[test]
    fn a_locked_file_in_a_chain_leaves_no_temporary_name() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rf-bulkrename-chain-{}", std::process::id()));
        let name = |i: usize| format!("img {i:03}.jpg");
        // 1 to 6 go up by one, and the same as a circle (6 becomes 1); the locked one is in the middle, first or last
        for (circle, locked) in [(false, 4), (false, 1), (false, 6), (true, 4), (true, 1), (true, 6)] {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for i in 1..=6 {
                std::fs::write(dir.join(name(i)), i.to_string()).unwrap();
            }
            let to = |i: usize| if circle && i == 6 { 1 } else { i + 1 };
            let pairs: Vec<_> = (1..=6).map(|i| (name(i), name(to(i)))).collect();
            let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(name(locked))).unwrap();
            let (done, errors) = rename_all(&dir, &pairs);
            drop(lock);
            assert!(!errors.is_empty());
            // what stands before the locked one has no free name to go to; in a circle that is every file
            let moved = |i: usize| !circle && i > locked;
            for i in 1..=6 {
                let at = dir.join(name(if moved(i) { to(i) } else { i }));
                assert_eq!(std::fs::read_to_string(&at).ok(), Some(i.to_string()), "circle {circle}, locked {locked}, file {i}: {errors:?}");
            }
            assert_eq!(done.len(), (1..=6).filter(|&i| moved(i)).count());
            // and Ctrl+Z takes back the ones that moved
            let (_, errors) = rename_all(&dir, &crate::undo::reversed(&done));
            assert!(errors.is_empty(), "{errors:?}");
            assert!((1..=6).all(|i| std::fs::read_to_string(dir.join(name(i))).is_ok_and(|t| t == i.to_string())));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Holding the file open with share_mode requires Windows (#5071).
    #[cfg(windows)]
    #[test]
    fn run_plan_rollback_preserves_files_when_swap_step_fails() {
        use super::run_plan;
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rf-bulkrename-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
        std::fs::write(dir.join("b.txt"), b"beta").unwrap();
        // Hold a.txt exclusively so moving a.txt -> b.txt (and tmp -> a.txt) fails;
        // rollback must restore b.txt from its temp file without replacing a.txt.
        let _lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join("a.txt")).unwrap();
        let (done, errs) = run_plan(&dir, &[("a.txt".into(), "b.txt".into()), ("b.txt".into(), "a.txt".into())]);
        drop(_lock);
        assert!(!errs.is_empty(), "locked swap must report errors");
        assert!(done.is_empty(), "nothing got a new name: {done:?}");
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"beta");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
