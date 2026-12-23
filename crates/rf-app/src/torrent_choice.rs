//! Choosing which files of a torrent to download: the torrent's folders as a tree with check boxes (a folder's box ticks or clears
//! everything in it, and shows when only part of it is ticked), in a list that draws only the rows on the screen.
//!
//! WHY (HyperDownload issue 4: "this window lags badly and the choice is awkward, you have to scroll through everything, why not a
//! tree"): the files were rows of the plain dialog, one element each, all of them drawn every frame, and a torrent of a few thousand
//! files made the window crawl; and without folders a season of a series was a flat list to tick one by one.
//!
//! Painted over the window by the workspace, like the column chooser; one at a time. The answer goes back to the download's thread:
//! the original indexes of the ticked files, or `None` when the choice is cancelled (also when the window goes away).

use std::sync::mpsc::Sender;

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::t;
use crate::theme::{self, Palette};

// ------------------------------------------------------------------ the tree (pure)

/// One row of the tree: a folder or a file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Node {
    pub name: String,
    pub depth: usize,
    /// The files under it (a file: itself), as a range of `Tree::order`: a folder's files are next to each other there, because
    /// the files are sorted by their path.
    pub files: std::ops::Range<usize>,
    /// A folder: the index of the first node after its subtree (to skip it when it is closed). A file: `None`.
    pub end: Option<usize>,
    pub bytes: u64,
}

impl Node {
    pub fn is_folder(&self) -> bool {
        self.end.is_some()
    }
}

/// What a folder's box shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    None,
    Some,
    All,
}

pub(crate) struct Tree {
    /// The files' original indexes, sorted by path.
    pub order: Vec<usize>,
    pub nodes: Vec<Node>,
    /// By original index.
    pub checked: Vec<bool>,
    /// By node index (files: unused).
    pub open: Vec<bool>,
    /// By original index.
    pub sizes: Vec<u64>,
}

fn parts(path: &str) -> Vec<&str> {
    path.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
}

impl Tree {
    /// The tree of `files` (path inside the torrent, bytes), `suggested` ticked. Folders are open down to where the tree first
    /// branches (a torrent is mostly one folder, often with one more inside it), the rest closed.
    pub fn new(files: &[(String, u64)], suggested: &[usize]) -> Tree {
        let mut order: Vec<usize> = (0..files.len()).collect();
        order.sort_by(|&a, &b| {
            let (pa, pb) = (parts(&files[a].0), parts(&files[b].0));
            // (folders before the files beside them, as a file manager lists them; then by name, case ignored)
            let n = pa.len().min(pb.len());
            for i in 0..n {
                let last_a = i + 1 == pa.len();
                let last_b = i + 1 == pb.len();
                if last_a != last_b {
                    return if last_a { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Less };
                }
                let c = rf_core::sort::natural_cmp(&pa[i].to_lowercase(), &pb[i].to_lowercase());
                if c != std::cmp::Ordering::Equal {
                    return c;
                }
            }
            pa.len().cmp(&pb.len())
        });
        let mut nodes: Vec<Node> = Vec::new();
        // the folders being filled: (their name, their node)
        let mut stack: Vec<(String, usize)> = Vec::new();
        for (pos, &ix) in order.iter().enumerate() {
            let p = parts(&files[ix].0);
            let dirs = &p[..p.len().saturating_sub(1)];
            let mut keep = 0;
            while keep < stack.len() && keep < dirs.len() && stack[keep].0 == dirs[keep] {
                keep += 1;
            }
            while stack.len() > keep {
                let (_, n) = stack.pop().expect("a folder");
                nodes[n].end = Some(nodes.len());
            }
            for d in &dirs[keep..] {
                nodes.push(Node { name: d.to_string(), depth: stack.len(), files: pos..pos, end: Some(0), bytes: 0 });
                stack.push((d.to_string(), nodes.len() - 1));
            }
            let bytes = files[ix].1;
            for (_, n) in &stack {
                nodes[*n].files.end = pos + 1;
                nodes[*n].bytes += bytes;
            }
            let name = p.last().map(|s| s.to_string()).unwrap_or_else(|| files[ix].0.clone());
            nodes.push(Node { name, depth: stack.len(), files: pos..pos + 1, end: None, bytes });
        }
        while let Some((_, n)) = stack.pop() {
            nodes[n].end = Some(nodes.len());
        }
        let mut checked = vec![false; files.len()];
        for &i in suggested {
            if let Some(c) = checked.get_mut(i) {
                *c = true;
            }
        }
        // open down to the first folder that holds more than one thing, when the torrent is one folder; several things at the top
        // stay closed, so that all of them are seen at once
        let mut open = vec![false; nodes.len()];
        let top = nodes.iter().filter(|n| n.depth == 0).count();
        let mut i = if top == 1 { 0 } else { nodes.len() };
        while i < nodes.len() && nodes[i].is_folder() {
            open[i] = true;
            let end = nodes[i].end.expect("a folder");
            let children = (i + 1..end).filter(|&c| nodes[c].depth == nodes[i].depth + 1).count();
            if children != 1 {
                break;
            }
            i += 1;
        }
        Tree { order, nodes, checked, open, sizes: files.iter().map(|f| f.1).collect() }
    }

    /// The nodes shown, top to bottom: everything not inside a closed folder.
    pub fn rows(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.nodes.len() {
            out.push(i);
            i = match self.nodes[i].end {
                Some(end) if !self.open[i] => end,
                _ => i + 1,
            };
        }
        out
    }

    pub fn mark(&self, node: usize) -> Mark {
        let r = self.nodes[node].files.clone();
        let on = self.order[r.clone()].iter().filter(|&&f| self.checked[f]).count();
        if on == 0 {
            Mark::None
        } else if on == r.len() {
            Mark::All
        } else {
            Mark::Some
        }
    }

    /// A click on a box: a file flips; a folder ticks everything in it, or clears it when all of it is ticked.
    pub fn toggle(&mut self, node: usize) {
        let to = self.mark(node) != Mark::All;
        for &f in &self.order[self.nodes[node].files.clone()] {
            self.checked[f] = to;
        }
    }

    pub fn set_all(&mut self, on: bool) {
        self.checked.iter_mut().for_each(|c| *c = on);
    }

    /// The bytes of the ticked files.
    pub fn chosen_bytes(&self) -> u64 {
        self.checked.iter().zip(&self.sizes).filter(|(c, _)| **c).map(|(_, b)| *b).sum()
    }

    /// The ticked files' original indexes, in their original order.
    pub fn chosen(&self) -> Vec<usize> {
        (0..self.checked.len()).filter(|&i| self.checked[i]).collect()
    }
}

// ------------------------------------------------------------------ the layer

struct Host(Option<(AnyWindowHandle, Entity<ChoiceView>, Option<FocusHandle>)>);
impl Global for Host {}

/// Opens the choice over `window`. A choice still open there answers "cancelled" first.
pub fn open(name: String, files: Vec<(String, u64)>, suggested: Vec<usize>, reply: Sender<Option<Vec<usize>>>, window: &mut Window, cx: &mut App) {
    if is_open(window, cx) {
        close(window, cx);
    }
    crate::hover_tip::dismiss(cx);
    let restore = window.focused(cx);
    let view = cx.new(|cx| ChoiceView { tree: Tree::new(&files, &suggested), name: name.into(), reply: Some(reply), error: None, scroll: UniformListScrollHandle::new(), focus: cx.focus_handle() });
    let focus = view.read(cx).focus.clone();
    window.focus(&focus, cx);
    cx.set_global(Host(Some((window.window_handle(), view, restore))));
    window.refresh();
}

/// Takes the layer away. It never touches the view itself: it is called from the view's own handlers, while the view is being
/// updated (updating it again there panicked: Escape and Cancel closed rustyfiles). An answer not given by then is "cancelled",
/// given when the view goes (`Drop`), so the download's thread never waits for ever.
fn close(window: &mut Window, cx: &mut App) {
    let Some(Some((_, _, restore))) = cx.try_global::<Host>().map(|h| h.0.clone()) else { return };
    cx.set_global(Host(None));
    if let Some(f) = restore {
        window.focus(&f, cx);
    }
    window.refresh();
}

/// The choice to paint over the window (the workspace puts it last), if one is open in it.
pub fn overlay(window: &Window, cx: &App) -> Option<AnyElement> {
    let (handle, view, _) = cx.try_global::<Host>()?.0.as_ref()?;
    (*handle == window.window_handle()).then(|| view.clone().into_any_element())
}

pub fn is_open(window: &Window, cx: &App) -> bool {
    cx.try_global::<Host>().and_then(|h| h.0.as_ref()).is_some_and(|(handle, _, _)| *handle == window.window_handle())
}

struct ChoiceView {
    tree: Tree,
    name: SharedString,
    reply: Option<Sender<Option<Vec<usize>>>>,
    error: Option<SharedString>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

impl ChoiceView {
    fn answer(&mut self, chosen: Option<Vec<usize>>) {
        if let Some(tx) = self.reply.take() {
            let _ = tx.send(chosen);
        }
    }

    fn download(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = self.tree.chosen();
        if chosen.is_empty() {
            self.error = Some(t!("En az bir dosya seçin").into());
            cx.notify();
            return;
        }
        self.answer(Some(chosen));
        close(window, cx);
    }

    fn render_rows(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = Palette::for_window(window);
        let rows = self.tree.rows();
        let mut out = Vec::new();
        for r in range {
            let Some(&n) = rows.get(r) else { break };
            let node = &self.tree.nodes[n];
            let folder = node.is_folder();
            let mark = self.tree.mark(n);
            let open = self.tree.open[n];
            let on = mark != Mark::None;
            let box_el = div()
                .size(px(16.))
                .flex_shrink_0()
                .rounded(px(4.))
                .border_1()
                .border_color(if on { p.accent } else { p.border })
                .flex()
                .items_center()
                .justify_center()
                .when(on, |d| d.bg(p.accent))
                .when(mark == Mark::All, |d| d.child(Icon::new(L::Check).size(icon::XS).text_color(p.accent_text)))
                .when(mark == Mark::Some, |d| d.child(Icon::new(L::Minus).size(icon::XS).text_color(p.accent_text)));
            let chevron = div()
                .id(("tc-chev", n))
                .size(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .when(folder, |d| {
                    d.hover(|s| s.bg(p.hover))
                        .child(Icon::new(if open { L::ChevronDown } else { L::ChevronRight }).size(icon::SM).text_color(p.text_secondary))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            v.tree.open[n] = !v.tree.open[n];
                            cx.notify();
                        }))
                });
            out.push(
                h_flex()
                    .id(("tc-row", n))
                    .w_full()
                    .h(px(30.))
                    .pl(px(8. + 18. * node.depth as f32))
                    .pr_2()
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .rounded(theme::RADIUS_SM)
                    .hover(|s| s.bg(p.hover))
                    .child(chevron)
                    .child(box_el)
                    .child(Icon::new(if folder { L::Folder } else { L::File }).size(px(15.)).text_color(if folder { p.accent } else { p.text_secondary }))
                    .child(div().flex_1().min_w_0().truncate().text_sm().child(node.name.clone()))
                    .child(div().flex_shrink_0().text_xs().text_color(p.text_secondary).child(rf_core::format::size(node.bytes)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.tree.toggle(n);
                        v.error = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        out
    }
}

impl Drop for ChoiceView {
    fn drop(&mut self) {
        self.answer(None);
    }
}

impl Render for ChoiceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let n = self.tree.rows().len();
        let chosen = self.tree.chosen();
        let bytes = self.tree.chosen_bytes();
        let summary = format!("{} / {} · {}", chosen.len(), self.tree.checked.len(), rf_core::format::size(bytes));
        let list = uniform_list("tc-list", n, cx.processor(|this, range, window, cx| this.render_rows(range, window, cx))).track_scroll(&self.scroll).flex_1().px_2();
        let small = |id: &'static str, label: SharedString| {
            div().id(id).px_2().py_1().rounded(theme::RADIUS_SM).text_xs().cursor_pointer().bg(p.hover).hover(|s| s.bg(p.border)).child(label)
        };
        let button = |id: &'static str, label: SharedString, primary: bool| {
            div()
                .id(id)
                .px_4()
                .py_1p5()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .cursor_pointer()
                .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).border_2().border_color(transparent_black()))
                .when(!primary, |d| d.bg(p.hover))
                .when(primary, |d| d.hover(|s| p.dialog_primary_hover(s)).active(|s| s.bg(p.dialog_colored_button(p.accent, true))))
                .when(!primary, |d| d.hover(|s| s.bg(p.dialog_button_hover())).active(|s| s.bg(p.dialog_button_pressed())))
                .child(label)
        };
        div()
            .id("torrent-choice-layer")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.35))
            .occlude()
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.stop_propagation();
                    v.answer(None);
                    close(window, cx);
                }
                "enter" => {
                    cx.stop_propagation();
                    v.download(window, cx);
                }
                _ => {}
            }))
            .child(
                v_flex()
                    .id("torrent-choice")
                    .w(px(620.))
                    .h(px(560.))
                    .max_h(relative(0.9))
                    .max_w(relative(0.95))
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .overflow_hidden()
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        v_flex()
                            .p_4()
                            .gap_1()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).truncate().child(self.name.clone()))
                            .child(div().text_sm().text_color(p.text_secondary).child(t!("İndirilecek dosyaları seçin"))),
                    )
                    .child(
                        h_flex()
                            .px_4()
                            .pb_2()
                            .gap_2()
                            .items_center()
                            .child(small("tc-all", t!("Tümünü seç").into()).on_click(cx.listener(|v, _, _, cx| {
                                v.tree.set_all(true);
                                v.error = None;
                                cx.notify();
                            })))
                            .child(small("tc-none", t!("Seçimi kaldır").into()).on_click(cx.listener(|v, _, _, cx| {
                                v.tree.set_all(false);
                                cx.notify();
                            })))
                            .child(div().flex_1())
                            .child(div().text_xs().text_color(p.text_secondary).child(summary)),
                    )
                    .child(div().mx_4().flex_1().min_h_0().flex().flex_col().rounded(theme::RADIUS_SM).border_1().border_color(p.border).bg(p.content_bg).py_1().child(list))
                    .child(
                        h_flex()
                            .p_4()
                            .gap_2()
                            .items_center()
                            .children(self.error.clone().map(|e| div().flex_1().text_sm().text_color(p.danger).child(e)))
                            .when(self.error.is_none(), |d| d.child(div().flex_1()))
                            .child(button("tc-cancel", t!("İptal").into(), false).on_click(cx.listener(|v, _, window, cx| {
                                v.answer(None);
                                close(window, cx);
                            })))
                            .child(button("tc-download", t!("İndir").into(), true).on_click(cx.listener(|v, _, window, cx| v.download(window, cx)))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Mark, Tree};

    fn files(paths: &[&str]) -> Vec<(String, u64)> {
        paths.iter().map(|p| (p.to_string(), 10)).collect()
    }

    fn names(t: &Tree) -> Vec<String> {
        t.rows().iter().map(|&n| format!("{}{}", "  ".repeat(t.nodes[n].depth), t.nodes[n].name)).collect()
    }

    /// HyperDownload issue 4: the files as folders, folders first, natural order.
    #[test]
    fn a_torrents_files_become_a_tree() {
        let f = files(&["Show/S01/E10.mkv", "Show/S01/E2.mkv", "Show/readme.txt", "Show/S02/E1.mkv"]);
        let mut t = Tree::new(&f, &[0, 1, 2, 3]);
        t.open.iter_mut().for_each(|o| *o = true);
        assert_eq!(names(&t), ["Show", "  S01", "    E2.mkv", "    E10.mkv", "  S02", "    E1.mkv", "  readme.txt"]);
        // the folder's size is its files'
        assert_eq!(t.nodes[0].bytes, 40);
    }

    #[test]
    fn a_folder_opens_down_to_where_it_branches_and_hides_its_rows_when_closed() {
        let f = files(&["Show/S01/E1.mkv", "Show/S02/E1.mkv"]);
        let mut t = Tree::new(&f, &[]);
        assert_eq!(names(&t), ["Show", "  S01", "  S02"], "the single top folder is open, the season folders closed");
        t.open[0] = false;
        assert_eq!(names(&t), ["Show"]);
    }

    #[test]
    fn a_folders_box_ticks_or_clears_all_of_it_and_shows_a_part() {
        let f = files(&["A/x", "A/y", "B/z"]);
        let mut t = Tree::new(&f, &[0]);
        let a = 0;
        assert_eq!(t.mark(a), Mark::Some);
        t.toggle(a);
        assert_eq!(t.mark(a), Mark::All);
        assert_eq!(t.chosen(), [0, 1]);
        t.toggle(a);
        assert_eq!(t.mark(a), Mark::None);
        t.set_all(true);
        assert_eq!(t.chosen(), [0, 1, 2]);
        assert_eq!(t.chosen_bytes(), 30);
    }

    /// Several folders at the top: all closed, all in view (the first one used to be open, the others far below it).
    #[test]
    fn several_things_at_the_top_start_closed() {
        let t = Tree::new(&files(&["Extras/a.jpg", "Extras/b.jpg", "Season 1/e1.mkv", "readme.txt"]), &[]);
        assert_eq!(names(&t), ["Extras", "Season 1", "readme.txt"]);
    }

    #[test]
    fn a_torrent_of_one_file_and_backslashes_work() {
        let t = Tree::new(&files(&["movie.mkv"]), &[0]);
        assert_eq!(names(&t), ["movie.mkv"]);
        let t = Tree::new(&files(&[r"Pack\a.txt", r"Pack\b.txt"]), &[]);
        assert_eq!(names(&t), ["Pack", "  a.txt", "  b.txt"]);
    }

    /// The point of it: a big torrent is built at once (the list draws only what is on the screen).
    #[test]
    fn ten_thousand_files_are_quick() {
        let paths: Vec<String> = (0..10_000).map(|i| format!("Big/part{}/file{i}.bin", i / 100)).collect();
        let f: Vec<(String, u64)> = paths.iter().map(|p| (p.clone(), 1)).collect();
        let t0 = std::time::Instant::now();
        let mut t = Tree::new(&f, &(0..10_000).collect::<Vec<_>>());
        t.toggle(0);
        let _ = t.rows();
        let _ = t.chosen_bytes();
        assert!(t0.elapsed() < std::time::Duration::from_millis(500), "{:?}", t0.elapsed());
        assert_eq!(t.chosen().len(), 0);
    }
}
