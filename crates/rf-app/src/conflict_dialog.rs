//! "These items already exist", asked when a copy or move meets names already at the
//! destination. Two steps, like Windows 11: first three big answers for everything (replace,
//! skip, keep both), one click each; "Choose for each file…" turns the dialog into a list
//! with a choice per item and both versions' size and date. The copy thread waits for it.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::time::SystemTime;

use rf_ui::{Icon, IconName as L, tokens::icon};
use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::fastcopy::{Conflict, Resolve};

use crate::select_box::{Choice, select_box};
use crate::t;
use crate::theme::{self, Palette};

/// Rows drawn in the list; the rest keep both.
const SHOWN: usize = 200;

pub type Reply = Sender<Option<Vec<Resolve>>>;

pub(crate) fn cloud_folder(c: &Conflict) -> bool {
    (c.src_dir || c.dst_dir) && (rf_core::hyperdrive::is_cloud(&c.src) || rf_core::hyperdrive::is_cloud(&c.dst))
}

pub(crate) fn folder_note() -> &'static str {
    t!("Klasör değiştirilirse içindeki dosyaların üzerine tek tek sorulmadan yazılır.")
}

pub struct ConflictView {
    list: Vec<Conflict>,
    choice: Vec<Resolve>,
    /// The per-item list instead of the three big answers.
    each: bool,
    /// Keyboard highlight among the big answers (0..4).
    hl: usize,
    /// Taken by the first answer (the copy thread waits for exactly one).
    reply: Rc<RefCell<Option<Reply>>>,
    focus: FocusHandle,
}

struct Host(Option<(AnyWindowHandle, Entity<ConflictView>, Option<FocusHandle>)>);
impl Global for Host {}

/// Shows the dialog in `window` (or the active window, or any). No window: both are kept. The
/// reply can be answered by something else too (the strip or card of the Status Center):
/// whoever takes it first answers, and the other finds it gone.
pub fn show_shared(list: Vec<Conflict>, reply: Rc<RefCell<Option<Reply>>>, window: Option<AnyWindowHandle>, cx: &mut App) {
    let main_wins = crate::workspace::main_windows(cx);
    let cover_ids = crate::shell::cover::window_ids(cx);
    let can_render = |w: AnyWindowHandle| main_wins.contains(&w) || cover_ids.contains(&w.window_id());
    let cover_win = || cx.windows().into_iter().find(|w| cover_ids.contains(&w.window_id()));
    let target = window
        .filter(|w| can_render(*w))
        .or_else(|| cx.active_window().filter(|w| can_render(*w)))
        .or_else(|| main_wins.into_iter().next())
        .or_else(cover_win)
        .or(window)
        .or_else(|| cx.active_window())
        .or_else(|| cx.windows().first().copied());
    let Some(target) = target else {
        if let Some(r) = reply.borrow_mut().take() {
            let _ = r.send(Some(vec![Resolve::KeepBoth; list.len()]));
        }
        return;
    };
    let r2 = reply.clone();
    let shown = target.update(cx, move |_, window, cx| {
        crate::hover_tip::dismiss(cx);
        // one at a time: an older question still open is answered "cancel"
        if let Some(Some((_, old, _))) = cx.try_global::<Host>().map(|h| h.0.clone()) {
            old.update(cx, |v, _| v.send(None));
        }
        let restore = window.focused(cx);
        let n = list.len();
        let hl = usize::from(list.iter().any(cloud_folder));
        let view = cx.new(|cx| ConflictView { list, choice: vec![Resolve::KeepBoth; n], each: false, hl, reply: r2, focus: cx.focus_handle() });
        window.focus(&view.read(cx).focus.clone(), cx);
        let hwnd = crate::look::window::hwnd_of(window);
        if rf_win::desktop::cover::is_cover(hwnd) {
            rf_win::desktop::cover::activate(hwnd);
        } else {
            window.activate_window();
        }
        cx.set_global(Host(Some((window.window_handle(), view, restore))));
        window.refresh();
    });
    // the window is gone: the copy takes "no reply" as "cancel"
    if shown.is_err() {
        drop(reply.borrow_mut().take());
    }
}

/// Takes the dialog away without answering, when it is the one showing `reply`'s question
/// (somebody else answered from the strip or a card). A dialog showing another operation's
/// question stays: closing it would answer that one "cancel".
pub fn dismiss_if(reply: &Rc<RefCell<Option<Reply>>>, cx: &mut App) {
    let Some(Some((handle, view, _))) = cx.try_global::<Host>().map(|h| h.0.clone()) else { return };
    if !Rc::ptr_eq(&view.read(cx).reply, reply) {
        return;
    }
    if handle.update(cx, |_, window, cx| close(window, cx)).is_err() {
        cx.set_global(Host(None));
    }
}

pub fn current(window: &Window, cx: &App) -> Option<Entity<ConflictView>> {
    let (handle, view, _) = cx.try_global::<Host>()?.0.as_ref()?;
    (*handle == window.window_handle()).then(|| view.clone())
}

fn close(window: &mut Window, cx: &mut App) {
    let Some(Some((_, _, restore))) = cx.try_global::<Host>().map(|h| h.0.clone()) else { return };
    cx.set_global(Host(None));
    if let Some(f) = restore {
        window.focus(&f, cx);
    }
    window.refresh();
}

fn ms(t: Option<SystemTime>) -> Option<i64> {
    t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64)
}

/// The big answers, in order: (answer, icon). `None` = "choose for each".
const BIG: [(Option<Resolve>, L); 4] = [
    (Some(Resolve::Replace), L::Replace),
    (Some(Resolve::Skip), L::SkipForward),
    (Some(Resolve::KeepBoth), L::CopyPlus),
    (None, L::ListChecks),
];

impl ConflictView {
    fn send(&mut self, answer: Option<Vec<Resolve>>) {
        if let Some(r) = self.reply.borrow_mut().take() {
            let _ = r.send(answer);
        }
    }

    fn answer(&mut self, answer: Option<Vec<Resolve>>, window: &mut Window, cx: &mut Context<Self>) {
        self.send(answer);
        close(window, cx);
    }

    fn all(&mut self, r: Resolve, window: &mut Window, cx: &mut Context<Self>) {
        let v = vec![r; self.list.len()];
        self.answer(Some(v), window, cx);
    }

    /// Replace where the incoming file is newer, skip the rest.
    fn newer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let v = self
            .list
            .iter()
            .map(|c| match (c.src_time, c.dst_time) {
                (Some(a), Some(b)) if a > b && !c.mismatched() && !cloud_folder(c) => Resolve::Replace,
                _ => Resolve::Skip,
            })
            .collect();
        self.answer(Some(v), window, cx);
    }

    fn pick_big(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        match BIG[ix].0.clone() {
            Some(r) => self.all(r, window, cx),
            None => {
                self.each = true;
                cx.notify();
            }
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let first = usize::from(self.list.iter().any(cloud_folder));
        let end = BIG.len() - usize::from(self.list.len() == 1);
        match ev.keystroke.key.as_str() {
            "escape" if self.each => {
                self.each = false;
                cx.notify();
            }
            "escape" => self.answer(None, window, cx),
            "enter" if self.each => {
                let c = self.choice.clone();
                self.answer(Some(c), window, cx);
            }
            "enter" => self.pick_big(self.hl, window, cx),
            "down" if !self.each => {
                self.hl = if self.hl + 1 == end { first } else { self.hl + 1 };
                cx.notify();
            }
            "up" if !self.each => {
                self.hl = if self.hl == first { end - 1 } else { self.hl - 1 };
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Drop for ConflictView {
    /// Closed any other way (the window went away): the copy must not wait forever.
    fn drop(&mut self) {
        self.send(None);
    }
}

fn label(r: &Resolve) -> &'static str {
    match r {
        // (given on the strip only, for one item; it is not one of this list's choices)
        Resolve::KeepBoth | Resolve::As(_) => t!("İkisini de tut"),
        Resolve::Replace => t!("Değiştir"),
        Resolve::Skip => t!("Atla"),
    }
}

/// "23 bayt · 08.11.2026 05:57" (or "Klasör · …").
fn facts(size: u64, is_dir: bool, time: Option<SystemTime>) -> String {
    let mut parts = vec![if is_dir { t!("Klasör").to_string() } else { rf_core::format::size(size) }];
    if let Some(ms) = ms(time) {
        parts.push(rf_core::format::datetime_full(ms));
    }
    parts.join(" · ")
}

fn side(p: &Palette, title: &str, size: u64, is_dir: bool, time: Option<SystemTime>, newer: bool) -> Div {
    h_flex()
        .gap_1()
        .text_xs()
        .text_color(p.text_secondary)
        .child(div().w(px(56.)).flex_shrink_0().child(title.to_string()))
        .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(facts(size, is_dir, time)))
        .when(newer, |d| d.child(div().flex_shrink_0().px_1().rounded(px(3.)).bg(p.hover).text_color(p.accent).child(t!("daha yeni"))))
}

fn newer_flags(c: &Conflict) -> (bool, bool) {
    match (c.src_time, c.dst_time) {
        (Some(a), Some(b)) => (a > b, b > a),
        _ => (false, false),
    }
}

impl ConflictView {
    /// The three big answers and "choose for each".
    fn render_big(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let one = self.list.len() == 1;
        let text = |r: Option<Resolve>| -> (&'static str, &'static str) {
            match (r, one) {
                (Some(Resolve::Replace), true) => (t!("Dosyayı değiştir"), t!("Gelen dosya, hedeftekinin yerine geçer")),
                (Some(Resolve::Replace), false) => (t!("Dosyaları değiştir"), t!("Gelenler, hedeftekilerin yerine geçer")),
                (Some(Resolve::Skip), true) => (t!("Bu dosyayı atla"), t!("Hedefteki olduğu gibi kalır")),
                (Some(Resolve::Skip), false) => (t!("Bu dosyaları atla"), t!("Hedeftekiler olduğu gibi kalır")),
                (Some(Resolve::KeepBoth | Resolve::As(_)), true) => (t!("İkisini de tut"), t!("Gelen dosya \"(2)\" gibi yeni bir adla eklenir")),
                (Some(Resolve::KeepBoth | Resolve::As(_)), false) => (t!("İkisini de tut"), t!("Gelenler \"(2)\" gibi yeni adlarla eklenir")),
                (None, _) => (t!("Her dosya için seç…"), t!("Boyutları ve tarihleri karşılaştırarak")),
            }
        };
        let mut col = v_flex().px_4().gap_1();
        for (ix, (r, icon)) in BIG.iter().enumerate() {
            // "choose for each" only makes sense for several
            if r.is_none() && one || ix == 0 && self.list.iter().any(cloud_folder) {
                continue;
            }
            let (title, desc) = text(r.clone());
            let on = ix == self.hl;
            col = col.child(
                h_flex()
                    .id(("big", ix))
                    .px_3()
                    .py_2p5()
                    .gap_3()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .border_1()
                    .border_color(if on { p.border } else { gpui::transparent_black() })
                    .when(on, |d| d.bg(p.hover))
                    .hover(|s| s.bg(p.hover))
                    .active(|s| s.bg(p.pressed))
                    .cursor_pointer()
                    .child(div().w(px(3.)).h(px(28.)).rounded_full().when(on, |d| d.bg(p.accent)))
                    .child(Icon::new(*icon).size(icon::XL).text_color(if on { p.accent } else { p.text_secondary }))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(title))
                            .child(div().text_xs().text_color(p.text_secondary).child(desc)),
                    )
                    .when(r.is_none(), |d| d.child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        if *on && v.hl != ix {
                            v.hl = ix;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |v, _, window, cx| v.pick_big(ix, window, cx))),
            );
        }
        col
    }

    /// One row per item with its own answer.
    fn render_each(&self, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let me = cx.entity();
        let mut rows = v_flex().id("conflict-list").flex_1().min_h_0().overflow_y_scroll().gap_1().px_4();
        for (i, c) in self.list.iter().take(SHOWN).enumerate() {
            let name = rf_core::history::display_name(&c.src);
            let (src_newer, dst_newer) = newer_flags(c);
            let options: Vec<Resolve> = if c.mismatched() || cloud_folder(c) { vec![Resolve::KeepBoth, Resolve::Skip] } else { vec![Resolve::KeepBoth, Resolve::Replace, Resolve::Skip] };
            let current = self.choice[i].clone();
            let me2 = me.clone();
            rows = rows.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_3()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.content_bg)
                    .child(Icon::new(if c.src_dir { L::Folder } else { L::File }).size(icon::LG).text_color(p.text_secondary))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(div().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
                            .child(side(p, t!("Gelen"), c.src_size, c.src_dir, c.src_time, src_newer))
                            .child(side(p, t!("Hedefte"), c.dst_size, c.dst_dir, c.dst_time, dst_newer)),
                    )
                    .child(div().w(px(170.)).flex_shrink_0().child(select_box(SharedString::from(format!("conflict-{i}")), p, label(&current), move |_| {
                        options
                            .iter()
                            .map(|r| {
                                let me3 = me2.clone();
                                let r = r.clone();
                                Choice::new(label(&r), r == current, move |_, cx| {
                                    me3.update(cx, |v, cx| {
                                        v.choice[i] = r.clone();
                                        cx.notify();
                                    })
                                })
                            })
                            .collect()
                    }))),
            );
        }
        if self.list.len() > SHOWN {
            rows = rows.child(div().px_3().py_2().text_xs().text_color(p.text_secondary).child(format!("+{} · {}", self.list.len() - SHOWN, t!("diğerlerinde ikisi de tutulur"))));
        }
        rows
    }
}

fn button(p: &Palette, id: &'static str, text: &'static str, primary: bool) -> Stateful<Div> {
    div()
        .id(id)
        .min_w(px(96.))
        .h(px(32.))
        .px_4()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .cursor_pointer()
        .bg(if primary { p.accent } else { p.hover })
        .text_color(if primary { p.accent_text } else { p.text })
        .when(primary, |d| d.border_2().border_color(transparent_black()))
        .when(!primary, |d| d.border_1().border_color(p.border))
        .when(primary, |d| d.hover(|s| p.dialog_primary_hover(s)).active(|s| s.bg(p.dialog_colored_button(p.accent, true))))
        .when(!primary, |d| d.hover(|s| s.bg(p.dialog_button_hover())).active(|s| s.bg(p.dialog_button_pressed())))
        .child(text)
}

impl Render for ConflictView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let n = self.list.len();
        let folders = self.list.iter().any(cloud_folder);
        let place = |c: Option<&Conflict>, dst: bool| {
            if let Some(p) = c.and_then(|c| rf_core::hyperdrive::CloudPath::parse(if dst { &c.dst } else { &c.src })).and_then(|p| p.parent()) {
                return p.name().to_owned();
            }
            c.and_then(|c| if dst { c.dst.parent() } else { c.src.parent() }).map(rf_core::history::display_name).unwrap_or_default()
        };
        let route = format!("{} → {}", place(self.list.first(), false), place(self.list.first(), true));
        let title = if n == 1 { t!("Bu ad hedefte zaten var").to_string() } else { format!("{} {}", n, t!("öğe hedefte zaten var")) };

        // a single clash: both versions side by side under the title
        let single = (n == 1).then(|| {
            let c = &self.list[0];
            let (src_newer, dst_newer) = newer_flags(c);
            let name = rf_core::history::display_name(&c.src);
            h_flex()
                .mx_6()
                .mb_3()
                .px_3()
                .py_2()
                .gap_3()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .bg(p.content_bg)
                .child(Icon::new(if c.src_dir { L::Folder } else { L::File }).size(px(22.)).text_color(p.text_secondary))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(div().text_sm().overflow_hidden().text_ellipsis().whitespace_nowrap().child(name))
                        .child(side(&p, t!("Gelen"), c.src_size, c.src_dir, c.src_time, src_newer))
                        .child(side(&p, t!("Hedefte"), c.dst_size, c.dst_dir, c.dst_time, dst_newer)),
                )
        });

        let body: AnyElement = if self.each { self.render_each(&p, cx).into_any_element() } else { self.render_big(&p, cx).into_any_element() };

        let footer = if self.each {
            h_flex()
                .gap_2()
                .child(
                    button(&p, "cf-back", t!("Geri"), false).on_click(cx.listener(|v, _, _, cx| {
                        v.each = false;
                        cx.notify();
                    })),
                )
                .child(div().flex_1())
                .child(button(&p, "cf-cancel", t!("İptal"), false).on_click(cx.listener(|v, _, window, cx| v.answer(None, window, cx))))
                .child(button(&p, "cf-go", t!("Devam"), true).on_click(cx.listener(|v, _, window, cx| {
                    let c = v.choice.clone();
                    v.answer(Some(c), window, cx);
                })))
        } else {
            h_flex()
                .gap_2()
                .items_center()
                .when(!folders, |d| d.child(
                    div()
                        .id("cf-newer")
                        .text_sm()
                        .text_color(p.accent)
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(t!("Yalnızca daha yenileri değiştir"))
                        .on_click(cx.listener(|v, _, window, cx| v.newer(window, cx))),
                ))
                .child(div().flex_1())
                .child(button(&p, "cf-cancel", t!("İptal"), false).on_click(cx.listener(|v, _, window, cx| v.answer(None, window, cx))))
        };

        div()
            .id("conflict-layer")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.35))
            .occlude()
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| v.on_key(ev, window, cx)))
            .child(
                v_flex()
                    .w(px(if self.each { 640. } else { 480. }))
                    .max_h(relative(0.85))
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .overflow_hidden()
                    .text_color(p.text)
                    .child(
                        v_flex()
                            .px_6()
                            .pt_6()
                            .pb_4()
                            .gap_1()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
                            .child(div().text_sm().text_color(p.text_secondary).overflow_hidden().text_ellipsis().whitespace_nowrap().child(route)),
                    )
                    .when(folders, |d| d.child(div().px_6().pb_2().text_xs().text_color(p.text_secondary).child(folder_note())))
                    .children(single)
                    .child(v_flex().min_h_0().flex_1().child(body))
                    .child(div().px_6().py_4().mt_3().bg(p.hover).border_t_1().border_color(p.divider).child(footer))
                    .with_animation("conflict-in", Animation::new(std::time::Duration::from_millis(160)).with_easing(ease_out_quint()), |el, t| {
                        el.opacity(t).mt(px(10. * (1. - t)))
                    }),
            )
    }
}
