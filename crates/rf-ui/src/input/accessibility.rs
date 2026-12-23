use super::InputState;
use gpui::{A11ySubtreeBuilder, Context, Div, Role, Stateful, StatefulInteractiveElement, Window, accesskit};
use unicode_segmentation::UnicodeSegmentation;

impl InputState {
    pub(super) fn accessible(&self, field: Stateful<Div>, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let role = if self.masked { Role::PasswordInput }
            else if self.rows.is_some() { Role::MultilineTextInput } else { Role::TextInput };
        let field = field.role(role);
        if !window.is_a11y_active() { return field; }
        let focus = self.focus.clone();
        let mut field = field.on_a11y_action(accesskit::Action::Focus, move |_, window, cx| {
            focus.focus(window, cx);
        });
        if !self.placeholder.is_empty() {
            field = field.aria_label(self.placeholder.clone()).aria_placeholder(self.placeholder.clone());
        }
        let full = self.rows.is_none() || self.value.text.len() <= 1024 * 1024;
        if full {
            let entity = cx.entity();
            field = field.on_a11y_action(accesskit::Action::SetValue, move |data, window, cx| {
                if let Some(accesskit::ActionData::Value(text)) = data {
                    entity.update(cx, |s, cx| s.edit(0..s.value.text.len(), text, false, window, cx));
                }
            });
        }
        if self.masked { return field; }
        if full { field = field.aria_value(self.value()); }
        let value = self.value.clone();
        let scale = window.scale_factor();
        let geometry = self.layout.as_ref().filter(|_| self.rows.is_none()).map(|l| {
            value.text.grapheme_indices(true).map(|(i, g)| {
                let b = l.bounds(i..i + g.len());
                accesskit::Rect {
                    x0: (f32::from(b.left()) * scale) as f64, x1: (f32::from(b.right()) * scale) as f64,
                    y0: (f32::from(b.top()) * scale) as f64, y1: (f32::from(b.bottom()) * scale) as f64,
                }
            }).collect::<Vec<_>>()
        });
        field.a11y_synthetic_children(move |builder| text_runs(builder, &value.text, value.anchor, value.head, full, geometry.as_deref()))
    }
}

// UI Automation's Text pattern needs text runs even for an empty editor.
// Character lengths and word starts are bytes in the AccessKit protocol.
pub(crate) fn text_runs(builder: &mut A11ySubtreeBuilder, text: &str, from: usize, to: usize, full: bool, geometry: Option<&[accesskit::Rect]>) {
    let mut start = if full { 0 } else { text.floor_char_boundary(to.saturating_sub(2048)) };
    let end = if full { text.len() } else { text.ceil_char_boundary((to + 2048).min(text.len())) };
    let mut anchor = None;
    let mut focus = None;
    let mut run = 0usize;
    let mut chars = 0;
    let mut continued = false;
    loop {
        let id = builder.synthetic_node_id(("field-text", run));
        let mut lengths = Vec::new();
        let mut bytes = 0;
        for g in text[start..end].graphemes(true).take(255) {
            // A pathological combining sequence cannot fit the protocol.
            let Ok(len) = u8::try_from(g.len()) else { return };
            lengths.push(len);
            bytes += g.len();
            if g == "\n" { break; }
        }
        let chunk = &text[start..start + bytes];
        let position = |offset| {
            if offset < start || offset > start + bytes { return None; }
            Some(accesskit::TextPosition {
                node: id, character_index: chunk.grapheme_indices(true).take_while(|(i, _)| start + i < offset).count(),
            })
        };
        anchor = position(from).or(anchor);
        focus = position(to).or(focus);
        let mut node = accesskit::Node::new(Role::TextRun);
        node.set_value(chunk);
        node.set_character_lengths(lengths.as_slice());
        let mut words = chunk.unicode_word_indices().peekable();
        let mut starts = Vec::new();
        for (n, (i, _)) in chunk.grapheme_indices(true).enumerate() {
            if words.next_if(|(at, _)| *at == i).is_some() { starts.push(n as u8); }
        }
        node.set_word_starts(starts.as_slice());
        node.set_text_direction(if super::first_strong_is_rtl(chunk) {
            accesskit::TextDirection::RightToLeft
        } else { accesskit::TextDirection::LeftToRight });
        if let Some(rects) = geometry.and_then(|all| all.get(chars..chars + lengths.len()))
            && let Some(first) = rects.first() {
            let bounds = rects.iter().fold(*first, |all, r| all.union(*r));
            node.set_bounds(bounds);
            let x: Vec<f32> = rects.iter().map(|r| (r.x0 - bounds.x0) as f32).collect();
            let widths: Vec<f32> = rects.iter().map(|r| (r.x1 - r.x0) as f32).collect();
            node.set_character_positions(x.as_slice());
            node.set_character_widths(widths.as_slice());
        }
        chars += lengths.len();
        if continued { node.set_previous_on_line(builder.synthetic_node_id(("field-text", run - 1))); }
        start += bytes;
        continued = start < end && !chunk.ends_with('\n');
        if continued { node.set_next_on_line(builder.synthetic_node_id(("field-text", run + 1))); }
        builder.push_child(id, node);
        if start == end && !chunk.ends_with('\n') { break; }
        run += 1;
    }
    if let (Some(anchor), Some(focus)) = (anchor, focus) {
        builder.parent_node().set_text_selection(accesskit::TextSelection { anchor, focus });
    }
}
