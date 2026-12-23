//! A snapshot contains small previews and stable IDs. All actions apply to the
//! displayed entry even if another program copies something before the next frame.

use super::*;
use crate::clip_panel::{self as clip, Edit, Status, ROW_H, Row};

#[derive(Clone, Copy, PartialEq)]
enum Stop { List, Pin, Delete, Clear, Action }

pub(super) struct Clipboard {
    rows: Vec<Row>,
    selected: usize,
    top: usize,
    page: usize,
    scroll: f32,
    focus: Stop,
    status: Status,
    revision: u64,
    pending: bool,
}

fn page(layout: Layout) -> usize {
    clip::page_size(layout.height - 2. * PAD - HEAD - TITLE)
}

impl Clipboard {
    pub(super) fn new(layout: Layout, cx: &App) -> Self {
        let mut list = Self {
            rows: Vec::new(), selected: 0, top: 0, page: page(layout), scroll: 0.,
            focus: Stop::List, status: clip::status(cx), revision: 0, pending: false,
        };
        list.enter();
        list
    }

    pub(super) fn enter(&mut self) {
        self.focus = if self.action().is_some() { Stop::Action } else { Stop::List };
    }

    fn action(&self) -> Option<&'static str> {
        match self.status {
            Status::Off | Status::Unavailable => Some(t!("Ayarları aç")),
            Status::Failed => Some(t!("Yeniden dene")),
            _ => None,
        }
    }

    fn range(&self) -> std::ops::Range<usize> {
        clip::visible_rows(self.selected, self.rows.len(), self.page, self.top)
    }

    fn refresh(&mut self, rows: Vec<Row>) {
        let id = self.rows.get(self.selected).map(|r| r.id);
        let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        self.selected = clip::selected_index(&ids, id, self.selected);
        self.rows = rows;
        self.top = self.range().start;
        if self.rows.is_empty() || self.focus == Stop::Clear && self.rows.iter().all(|r| r.pinned) {
            self.enter();
        }
    }

    pub(super) fn resize(&mut self, layout: Layout) {
        self.page = page(layout);
        self.top = self.range().start;
    }

    fn cycle(&mut self, tabs: &mut bool, back: bool) {
        let mut stops = vec![None];
        if self.action().is_some() {
            stops.push(Some(Stop::Action));
        } else if !self.rows.is_empty() {
            if self.rows.iter().any(|r| !r.pinned) { stops.push(Some(Stop::Clear)); }
            stops.extend([Some(Stop::List), Some(Stop::Pin), Some(Stop::Delete)]);
        }
        let i = stops.iter().position(|&s| s == (!*tabs).then_some(self.focus)).unwrap_or(0);
        let next = stops[(i + if back { stops.len() - 1 } else { 1 }) % stops.len()];
        *tabs = next.is_none();
        if let Some(stop) = next { self.focus = stop; }
    }
}

impl Panel {
    pub(in crate::emoji_panel) fn refresh_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(pages) = &mut self.pages else { return };
        let c = &mut pages.clipboard;
        let status = clip::status(cx);
        if status != c.status {
            c.status = status;
            c.enter();
            cx.notify();
        }
        let revision = clip::revision(cx);
        if c.pending || c.revision == revision || status != Status::Ready { return; }
        let Some(rows) = clip::snapshot(cx) else { return };
        let generation = pages.generation;
        c.pending = true;
        cx.spawn(async move |this, cx| {
            let rows = rows.await;
            let _ = this.update(cx, |v, cx| {
                let Some(p) = v.pages.as_mut().filter(|p| p.generation == generation && p.opening) else { return };
                let c = &mut p.clipboard;
                c.pending = false;
                if revision == clip::revision(cx) {
                    c.revision = revision;
                    c.refresh(rows);
                }
                cx.notify();
            });
        }).detach();
    }

    fn clip_edit(&self, generation: u64, edit: Edit, cx: &App) {
        if self.pages.as_ref().is_some_and(|p| p.generation == generation && p.opening && p.tab == Tab::Clipboard) {
            clip::edit(edit, cx);
        }
    }

    fn clip_action(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.pages.as_ref().filter(|p| p.tab == Tab::Clipboard && p.opening) else { return };
        let generation = p.generation;
        match p.clipboard.status {
            Status::Off | Status::Unavailable => cx.defer(move |cx| host::settings(generation, cx)),
            Status::Failed => {
                clip::sync(cx);
                self.refresh_clipboard(cx);
            }
            _ => {}
        }
    }

    pub(super) fn clip_key(&mut self, stroke: Stroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.pages else { return };
        let generation = p.generation;
        let c = &mut p.clipboard;
        match stroke {
            Stroke::BackTab | Stroke::Nav(ClipKey::Tab) => c.cycle(&mut p.tabs, matches!(stroke, Stroke::BackTab)),
            Stroke::Nav(ClipKey::Enter) if c.focus == Stop::Action => self.clip_action(cx),
            Stroke::Nav(key) if !c.rows.is_empty() => {
                let id = c.rows[c.selected].id;
                match key {
                    ClipKey::Delete => clip::edit(Edit::Delete(id), cx),
                    ClipKey::Enter => match c.focus {
                        Stop::Pin => clip::edit(Edit::Pin(id), cx),
                        Stop::Delete => clip::edit(Edit::Delete(id), cx),
                        Stop::Clear => clip::edit(Edit::Clear, cx),
                        Stop::List => cx.defer(move |cx| host::choose(generation, Tab::Clipboard, host::Choice::Clipboard(id), cx)),
                        Stop::Action => {}
                    },
                    _ => {
                        c.focus = Stop::List;
                        c.selected = clip::move_selection(c.selected, c.rows.len(), key, c.page);
                        c.top = c.range().start;
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn clip_page(&self, pages: &Pages, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let p = *palette;
        let c = &pages.clipboard;
        let generation = pages.generation;
        let focused = |stop| !pages.tabs && c.focus == stop;
        let mut body = v_flex().w_full().flex_1().min_h_0().overflow_hidden();
        if c.rows.is_empty() {
            let (title, hint) = match c.status {
                Status::Off => (t!("Pano geçmişi kapalı"), t!("Kopyaladıklarınızı burada görmek için Ayarlar’dan pano geçmişini açın.")),
                Status::Unavailable => (t!("Pano geçmişi kullanılamıyor"), t!("Windows tuşuyla rustyfiles Başlat menüsünü açmayı etkinleştirin.")),
                Status::Failed => (t!("Pano geçmişi başlatılamadı"), t!("Yeniden deneyin.")),
                Status::Ready if c.revision != 0 => (t!("Henüz kopyalanan bir şey yok"), t!("Metin, dosya veya resim kopyalamak için Ctrl+C’ye basın.")),
                _ => (t!("Pano geçmişi yükleniyor…"), ""),
            };
            return body.items_center().justify_center().gap(space::SM).px(space::MD).text_center()
                .when(pages.layout.height > 300., |d| d.child(Icon::new(L::ClipboardPaste).size(px(26.)).text_color(p.text_secondary)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(p.text_secondary).child(hint))
                .when_some(c.action(), |d, action| d.child(div().id("clip-settings").mt(space::BADGE_X).h(px(32.)).px(space::MD)
                    .rounded(radius::MEDIUM).flex().items_center().cursor_pointer().bg(p.selection)
                    .when(focused(Stop::Action), |d| d.border_2().border_color(p.accent))
                    .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed)).child(action)
                    .on_click(cx.listener(|v, _, _, cx| v.clip_action(cx)))))
                .into_any_element();
        }
        let clear = div().id("clip-clear").h(px(TITLE)).px(space::SM).rounded(radius::SMALL).flex().items_center().cursor_pointer()
            .when(focused(Stop::Clear), |d| d.border_2().border_color(p.accent))
            .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
            .child(div().truncate().child(t!("Tümünü temizle")))
            .tooltip(|_, cx| tooltip::label(t!("Sabitlenenler kalır"), cx))
            .on_click(cx.listener(move |v, _, _, cx| v.clip_edit(generation, Edit::Clear, cx)));
        body = body.child(h_flex().w_full().h(px(TITLE)).flex_none().px(space::BADGE_X).items_center().justify_between()
            .child(div().min_w_0().truncate().text_color(p.text_secondary).child(format!("{} · {}", t!("Pano geçmişi"), c.rows.len())))
            .when(c.rows.iter().any(|r| !r.pinned), |d| d.child(clear)));
        let mut list = v_flex().id("clip-list").w_full().relative()
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                let Some(p) = &mut v.pages else { return };
                let c = &mut p.clipboard;
                c.scroll -= f32::from(e.delta.pixel_delta(px(ROW_H)).y);
                let steps = (c.scroll / ROW_H) as isize;
                if steps == 0 || c.rows.is_empty() { return; }
                c.scroll %= ROW_H;
                c.top = c.top.saturating_add_signed(steps).min(c.rows.len().saturating_sub(c.page));
                c.selected = c.selected.clamp(c.top, c.top + c.page - 1);
                c.focus = Stop::List;
                p.tabs = false;
                cx.notify();
            }));
        for i in c.range() {
            let row = &c.rows[i];
            let id = row.id;
            let selected = i == c.selected;
            let (icon, label) = match &row.shown {
                clip::Preview::Text(s) => (L::FileText, s.clone()),
                clip::Preview::File(n) => (L::File, n.clone()),
                clip::Preview::Files(n) => (L::Files, t!("{n} dosya").replace("{n}", &n.to_string())),
                clip::Preview::Image(Some((w, h))) => (L::Image, t!("Resim {w} x {h}").replace("{w}", &w.to_string()).replace("{h}", &h.to_string())),
                clip::Preview::Image(None) => (L::Image, t!("Resim").to_owned()),
            };
            let small = |name: &'static str, icon: L, hint: &'static str, stop: Stop, edit: Edit, cx: &mut Context<Self>| {
                let color = if stop == Stop::Pin && row.pinned { p.accent } else { p.text_secondary };
                div().id((name, id as usize)).size(px(28.)).flex_none().flex().items_center().justify_center().rounded(radius::SMALL)
                    .when(selected && focused(stop), |d| d.border_2().border_color(p.accent))
                    .hover(move |s| s.bg(p.pressed)).child(Icon::new(icon).size(icon::SM).text_color(color))
                    .tooltip(move |_, cx| tooltip::label(hint, cx))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        cx.stop_propagation();
                        v.clip_edit(generation, edit, cx);
                    }))
            };
            let (pin, hint) = if row.pinned { (L::PinOff, t!("Sabitlemeyi kaldır")) } else { (L::Pin, t!("Sabitle")) };
            list = list.child(h_flex().id(("clip-row", id as usize)).w_full().h(px(ROW_H)).flex_none().px(space::SM).gap(space::XS)
                .items_center().rounded(radius::MEDIUM).cursor_pointer()
                .when(selected, |d| d.bg(p.selection))
                .when(selected && focused(Stop::List), |d| d.border_2().border_color(p.accent))
                .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                .child(Icon::new(icon).size(icon::MD).text_color(p.text_secondary))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .child(small("clip-pin", pin, hint, Stop::Pin, Edit::Pin(id), cx))
                .child(small("clip-delete", L::X, t!("Sil"), Stop::Delete, Edit::Delete(id), cx))
                .on_click(cx.listener(move |_, _, _, cx| cx.defer(move |cx| host::choose(generation, Tab::Clipboard, host::Choice::Clipboard(id), cx)))));
        }
        let bar = vertical_indicator(px(ROW_H * c.page as f32), px(ROW_H * c.rows.len() as f32),
            px(ROW_H * c.top as f32), px(0.), p.text_secondary);
        body.child(list.children(bar)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Clipboard, Row, Status, Stop, clip};

    fn list(status: Status) -> Clipboard {
        let mut c = Clipboard {
            rows: vec![], selected: 0, top: 0, page: 2, scroll: 0.,
            focus: Stop::List, status, revision: 0, pending: false,
        };
        c.enter();
        c
    }

    fn rows(ids: &[u64]) -> Vec<Row> {
        ids.iter().map(|&id| Row { id, pinned: id == 1, shown: clip::Preview::Text(id.to_string()) }).collect()
    }

    #[test]
    fn a_copy_keeps_the_same_entry_visible_and_clear_leaves_a_pinned_entry() {
        let mut c = list(Status::Ready);
        c.refresh(rows(&[1, 3, 2]));
        c.selected = 1;
        c.refresh(rows(&[1, 4, 3, 2]));
        assert_eq!(c.rows[c.selected].id, 3);
        assert_eq!(c.range(), 1..3);
        c.focus = Stop::Clear;
        c.refresh(rows(&[1]));
        assert_eq!(c.rows[c.selected].id, 1);
        assert!(c.focus == Stop::List);
        let mut tabs = true;
        c.cycle(&mut tabs, false);
        assert!(!tabs && c.focus == Stop::List);
    }

    #[test]
    fn tab_walks_only_available_actions_in_both_directions() {
        let mut tabs = true;
        let mut c = list(Status::Ready);
        c.refresh(rows(&[2]));
        for stop in [Stop::Clear, Stop::List, Stop::Pin, Stop::Delete] {
            c.cycle(&mut tabs, false);
            assert!(!tabs && c.focus == stop);
        }
        c.cycle(&mut tabs, false);
        assert!(tabs);
        c.cycle(&mut tabs, true);
        assert!(!tabs && c.focus == Stop::Delete);
        c.refresh(vec![]);
        c.cycle(&mut tabs, false);
        assert!(tabs);
        for status in [Status::Off, Status::Failed, Status::Unavailable] {
            let mut c = list(status);
            c.cycle(&mut tabs, false);
            assert!(!tabs && c.focus == Stop::Action);
            c.cycle(&mut tabs, true);
            assert!(tabs);
        }
    }
}
