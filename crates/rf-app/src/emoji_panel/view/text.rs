//! The two text tabs share grid navigation with Emoji, without tone or search.

use super::*;

impl Pages {
    fn text_mut(&mut self) -> &mut TextGrid {
        if self.tab == Tab::Kaomoji { &mut self.kaomoji } else { &mut self.symbols }
    }
}

impl Panel {
    pub(super) fn text_key(&mut self, stroke: Stroke, cx: &mut Context<Self>) {
        let Some(p) = &mut self.pages else { return };
        let (generation, tab) = (p.generation, p.tab);
        match stroke {
            Stroke::BackTab | Stroke::Nav(ClipKey::Tab) => {
                let back = stroke == Stroke::BackTab;
                let tabs = p.tabs;
                let g = &mut p.text_mut().grid;
                let next = if tabs { 0 } else if g.strip { 1 } else { 2 };
                let next = (next + if back { 2 } else { 1 }) % 3;
                g.strip = next == 1;
                p.tabs = next == 0;
            }
            Stroke::Nav(key) => {
                let t = p.text_mut();
                if key == ClipKey::Enter && !t.grid.strip {
                    let text = t.items[t.grid.selected].clone();
                    cx.defer(move |cx| host::choose(generation, tab, host::Choice::Text(text, None), cx));
                } else {
                    t.grid.navigate(match (rf_i18n::active().is_rtl(), key) {
                        (true, ClipKey::Left) => ClipKey::Right,
                        (true, ClipKey::Right) => ClipKey::Left,
                        _ => key,
                    });
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn text_page(&self, pages: &Pages, palette: &Palette, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let p = *palette;
        let (tab, generation) = (pages.tab, pages.generation);
        let t = if tab == Tab::Kaomoji { &pages.kaomoji } else { &pages.symbols };
        let g = &t.grid;
        let font = cx.global::<rf_ui::Theme>().font_family.clone();
        let l = g.layout;
        let active = g.active();
        let width = if t.faces { 160. } else { CELL };
        let inset = (l.width - 2. * PAD - l.cols as f32 * width) / 2.;
        let sample_size = if t.faces { typography::CAPTION.size.to_pixels(window.rem_size()) } else { px(17.) };
        let mut strip = h_flex().w_full().h(px(STRIP)).flex_none().items_center().justify_between();
        for (i, label) in t.names.into_iter().enumerate() {
            let sample = if t.faces { ["＾ᴗ＾", "♡", "T_T", "ಠ_ಠ", "⊙_⊙", "ᵔᴥᵔ"][i] }
                else { ["…", "±", "→", "€", "α", "◆"][i] };
            strip = strip.child(div().id(("text-group", i)).w(px(((l.width - 2. * PAD) / 6.).min(52.))).h(px(32.))
                .flex().items_center().justify_center().rounded(radius::MEDIUM).cursor_pointer()
                .text_size(sample_size).text_color(p.text_secondary)
                .when(i == active, |d| d.bg(p.selection).text_color(p.accent))
                .when(i == active && g.strip, |d| d.border_2().border_color(p.accent))
                .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed)).child(sample)
                .tooltip(move |_, cx| tooltip::label(label, cx))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(p) = v.pages.as_mut().filter(|p| p.tab == tab && p.generation == generation) {
                        p.tabs = false;
                        p.preview = None;
                        let g = &mut p.text_mut().grid;
                        g.jump(i);
                        g.strip = false;
                        cx.notify();
                    }
                })));
        }
        let mut viewport = div().id("text-grid").relative().w_full().h(px(l.viewport())).flex_none().overflow_hidden()
            .on_scroll(cx.listener(|v, e: &ScrollEvent, _, cx| {
                if let Some(p) = &mut v.pages {
                    p.preview = None;
                    let g = &mut p.text_mut().grid;
                    g.scroll_to(g.scroll - f32::from(e.delta.pixel_delta(px(CELL)).y));
                    cx.notify();
                }
            }));
        for row in &g.rows[g.visible()] {
            let y = row.y - g.scroll;
            if row.heading {
                viewport = viewport.child(div().absolute().top(px(y - TITLE)).left(px(inset) + space::XS.to_pixels(window.rem_size())).right(space::XS)
                    .h(px(TITLE)).flex().items_center().text_color(p.text_secondary)
                    .child(div().truncate().font_weight(FontWeight::MEDIUM).child(t.names[row.group])));
            }
            for col in 0..row.len {
                let id = row.first + col;
                let item = t.items[id].clone();
                let size = if t.faces {
                    let size = 15. * crate::settings::text_scale();
                    size * ((width - 14.) / measure(&item, px(size), &font, window)).min(1.)
                } else { 21. };
                let selected = g.selected == id;
                viewport = viewport.child(div().id(("text-item", id)).absolute().left(px(inset + col as f32 * width)).top(px(y))
                    .w(px(width)).h(px(CELL)).flex().items_center().justify_center().rounded(radius::MEDIUM).cursor_pointer()
                    .when(selected, |d| d.bg(p.selection))
                    .when(selected && !pages.tabs && !g.strip, |d| d.border_2().border_color(p.accent))
                    .hover(move |s| s.bg(p.hover)).active(move |s| s.bg(p.pressed))
                    .child(div().text_size(px(size)).whitespace_nowrap().child(item.clone()))
                    .on_mouse_move(cx.listener(move |v, _: &MouseMoveEvent, _, cx| {
                        if let Some(p) = &mut v.pages && p.preview != Some(id) {
                            p.preview = Some(id);
                            cx.notify();
                        }
                    }))
                    .on_hover(cx.listener(move |v, on: &bool, _, cx| {
                        if !*on && let Some(p) = &mut v.pages && p.preview == Some(id) {
                            p.preview = None;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let text = item.clone();
                        cx.defer(move |cx| host::choose(generation, tab, host::Choice::Text(text, None), cx));
                    })));
            }
        }
        let item = &t.items[pages.preview.filter(|&i| i < t.items.len()).unwrap_or(g.selected)];
        let label = if pages.tabs { tab.label().to_owned() }
            else if g.strip { t.names[active].to_owned() }
            else if t.faces { item.clone() }
            else { format!("{item}   U+{:04X}", item.chars().next().unwrap_or_default() as u32) };
        let footer = div().h(px(FOOT)).w_full().border_t(BORDER).border_color(p.divider).px(space::MD).flex().items_center()
            .child(div().truncate().child(label));
        v_flex().w_full().flex_1().min_h_0().child(strip).child(viewport).child(footer).into_any_element()
    }
}
