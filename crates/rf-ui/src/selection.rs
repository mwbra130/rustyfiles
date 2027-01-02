//! One window selection for read-only text. Endpoints are byte offsets in
//! document order, so neither scrolling nor a new wrap moves the anchor.

use crate::{Theme, input, tokens};
use gpui::*;
use std::{any::TypeId, cell::RefCell, ops::Range, rc::Rc};
use unicode_segmentation::UnicodeSegmentation;

gpui::actions!(rf_selection, [CopyText, SelectText]);

pub(crate) fn bindings() -> [KeyBinding; 3] {
    let context = Some("RfSelection");
    [
        KeyBinding::new("ctrl-c", CopyText, context),
        KeyBinding::new("ctrl-insert", CopyText, context),
        KeyBinding::new("ctrl-a", SelectText, context),
    ]
}

/// A block that lays out its own rows, such as a right-to-left paragraph.
/// Both hits and clipboard offsets refer to the original, unshaped string.
pub trait TextBlock {
    fn text(&self) -> &str;
    fn separator(&self) -> &'static str { "\n" }
    fn contains(&self, position: Point<Pixels>) -> bool;
    fn caret(&self, position: Point<Pixels>) -> usize;
    fn unit(&self, at: usize, clicks: usize) -> Range<usize>;
}

#[derive(Clone)]
enum Content {
    Plain(SharedString, TextLayout),
    Custom(Rc<dyn TextBlock>),
}

impl Content {
    fn text(&self) -> &str {
        match self {
            Self::Plain(text, _) => text,
            Self::Custom(block) => block.text(),
        }
    }

    fn separator(&self) -> &'static str {
        match self {
            Self::Plain(..) => "\n",
            Self::Custom(block) => block.separator(),
        }
    }

    fn same_text(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Plain(a, _), Self::Plain(b, _)) => a == b,
            (Self::Custom(a), Self::Custom(b)) => Rc::ptr_eq(a, b) || a.text() == b.text(),
            _ => false,
        }
    }

    fn contains(&self, p: Point<Pixels>) -> bool {
        match self {
            Self::Plain(_, layout) => layout.index_for_position(p).is_ok(),
            Self::Custom(block) => block.contains(p),
        }
    }

    fn unit(&self, p: Point<Pixels>, clicks: usize) -> Range<usize> {
        let text = self.text();
        let at = match self {
            Self::Custom(block) => block.caret(p),
            Self::Plain(_, layout) => {
                match layout.index_for_position(p) {
                    Ok(at) if clicks == 1 => nearest(text, layout, at, p),
                    Ok(at) | Err(at) => at,
                }
            }
        };
        let at = text.floor_char_boundary(at.min(text.len()));
        if clicks == 1 { return at..at; }
        match self {
            Self::Custom(block) => block.unit(at, clicks),
            Self::Plain(..) => plain_unit(text, at, clicks),
        }
    }
}

fn nearest(text: &str, layout: &TextLayout, at: usize, p: Point<Pixels>) -> usize {
    let Some(rest) = text.get(at..) else { return at };
    let Some(g) = rest.graphemes(true).next() else { return at };
    if g.contains('\n') { return at; }
    let after = at + g.len();
    let (Some(left), Some(right)) = (layout.position_for_index(at), layout.position_for_index(after)) else { return at };
    if p.y < right.y || p.y >= right.y + layout.line_height() { return at; }
    // The upstream caret at a soft break is on the previous row.
    let x = if left.y == right.y { left.x } else { layout.bounds().left() };
    if (p.x - right.x).abs() < (p.x - x).abs() { after } else { at }
}

fn plain_unit(text: &str, at: usize, clicks: usize) -> Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    if clicks >= 3 || start == end { return start..end; }
    let hit = at.min(end - 1);
    text[start..end].split_word_bound_indices().find_map(|(i, word)| {
        let range = start + i..start + i + word.len();
        range.contains(&hit).then_some(range)
    }).unwrap_or(at..at)
}

#[derive(Clone)]
pub(crate) struct Block {
    id: GlobalElementId,
    hit: Hitbox,
    content: Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct End {
    block: usize,
    bytes: Range<usize>,
}

#[derive(Clone, PartialEq, Eq)]
struct Span {
    anchor: End,
    head: End,
    clicks: usize,
}

impl Span {
    fn all(first: usize, last: usize, len: usize) -> Self {
        let anchor = End { block: first, bytes: 0..0 };
        let head = End { block: last, bytes: len..len };
        Self { anchor, head, clicks: 1 }
    }

    // Keep both edges of the original word when a double-click drag reverses.
    fn range(&self, block: usize, len: usize) -> Option<Range<usize>> {
        let (a, b) = (&self.anchor, &self.head);
        let (start, end) = if a.block == b.block {
            if block != a.block { return None; }
            (a.bytes.start.min(b.bytes.start), a.bytes.end.max(b.bytes.end))
        } else {
            let (lo, hi) = if a.block < b.block { (a, b) } else { (b, a) };
            if block < lo.block || block > hi.block { return None; }
            (if block == lo.block { lo.bytes.start } else { 0 }, if block == hi.block { hi.bytes.end } else { len })
        };
        (start < end && end <= len).then_some(start..end)
    }

    fn copy<'a>(&self, blocks: impl Iterator<Item = (&'a str, &'static str)>) -> String {
        let mut text = String::new();
        let first = self.anchor.block.min(self.head.block);
        let last = self.anchor.block.max(self.head.block);
        let mut started = false;
        for (i, (source, separator)) in blocks.enumerate().take(last + 1).skip(first) {
            let part = self.range(i, source.len()).and_then(|r| source.get(r));
            // Empty cells still occupy a column when pasted into a sheet.
            if part.is_none() && !source.is_empty() { continue; }
            if started { text.push_str(separator); }
            text.push_str(part.unwrap_or_default());
            started = true;
        }
        text
    }
}

#[derive(Default)]
struct State {
    blocks: Vec<Block>,
    span: Option<Span>,
    dragging: bool,
    scroll_pending: bool,
    pointer: Point<Pixels>,
    scrolled: bool,
}

impl State {
    fn clear(&mut self) -> bool {
        self.dragging = false;
        self.scrolled = false;
        self.span.take().is_some()
    }

    fn hit(&self, p: Point<Pixels>, window: &Window) -> Option<usize> {
        self.blocks.iter().rposition(|b| b.hit.bounds.contains(&p) && b.hit.is_hovered(window) && b.content.contains(p))
    }

    fn press(&mut self, block: usize, p: Point<Pixels>, clicks: usize, shift: bool) {
        let extend = shift && clicks == 1;
        let clicks = self.span.as_ref().filter(|_| extend).map_or(clicks.max(1), |s| s.clicks);
        let head = End { block, bytes: self.blocks[block].content.unit(p, clicks) };
        let anchor = self.span.as_ref().filter(|_| extend).map_or_else(|| head.clone(), |s| s.anchor.clone());
        self.span = Some(Span { anchor, head, clicks });
        self.pointer = p;
        self.dragging = true;
    }

    fn drag(&mut self, p: Point<Pixels>) -> bool {
        if !self.dragging { return false; }
        self.pointer = p;
        let Some(span) = self.span.as_mut() else { return false };
        // A gap between paragraphs belongs to the nearest edge. In a table
        // the horizontal distance breaks ties between cells on the same row.
        let Some(block) = nearest_block(self.blocks.iter().map(|b| (b.hit.bounds, b.hit.content_mask.bounds)), p) else { return false };
        let b = &self.blocks[block];
        let head = End { block, bytes: b.content.unit(p, span.clicks) };
        if head == span.head { return false; }
        span.head = head;
        true
    }
}

/// The nearest block to `p` by (vertical, horizontal) distance to its visible
/// part; the first block wins a tie. Scanned in reverse so the block under
/// the pointer, usually near the end of a drag, sets a best distance early:
/// a block whose full bounds are already farther than that cannot win, since
/// its visible part lies inside them, so its intersect is skipped.
fn nearest_block(rects: impl DoubleEndedIterator<Item = (Bounds<Pixels>, Bounds<Pixels>)> + ExactSizeIterator, p: Point<Pixels>) -> Option<usize> {
    let mut best: Option<(usize, (Pixels, Pixels))> = None;
    for (i, (bounds, mask)) in rects.enumerate().rev() {
        if let Some((_, bd)) = best {
            if distance(bounds, p) > bd { continue; }
        }
        let r = bounds.intersect(&mask);
        if r.size.width <= px(0.) || r.size.height <= px(0.) { continue; }
        let d = distance(r, p);
        if best.is_none_or(|(_, bd)| d <= bd) { best = Some((i, d)); }
    }
    best.map(|(i, _)| i)
}

fn distance(r: Bounds<Pixels>, p: Point<Pixels>) -> (Pixels, Pixels) {
    ((r.top() - p.y).max(p.y - r.bottom()).max(px(0.)), (r.left() - p.x).max(p.x - r.right()).max(px(0.)))
}

#[derive(Clone)]
pub struct Selection {
    state: Rc<RefCell<State>>,
    focus: FocusHandle,
    viewer: bool,
}

impl Selection {
    /// The empty element path belongs to the window, even across child views.
    /// Mount this element before the content so its paint sees all prepainted blocks.
    pub fn for_window(window: &mut Window, cx: &mut App) -> Self {
        thread_local! { static ROOT: GlobalElementId = GlobalElementId::default(); }
        ROOT.with(|id| window.with_element_state_mut(id, |slot: &mut Option<Self>, _| {
            slot.get_or_insert_with(|| Self { state: Rc::default(), focus: cx.focus_handle(), viewer: false }).clone()
        }))
    }

    /// DirectLook routes keys through the viewer even when activation moved focus.
    pub fn viewer(mut self) -> Self {
        self.viewer = true;
        self
    }

    pub fn is_selectable_at(&self, p: Point<Pixels>, window: &Window) -> bool {
        self.state.borrow().hit(p, window).is_some()
    }

    pub(crate) fn block_bounds(&self, id: &ElementId) -> Option<Bounds<Pixels>> {
        self.state.borrow().blocks.iter().find(|b| b.id.contains(id)).map(|b| b.hit.bounds)
    }

    pub fn copy(&self, cx: &mut App) -> bool {
        let state = self.state.borrow();
        let Some(span) = &state.span else { return false };
        let text = span.copy(state.blocks.iter().map(|b| (b.content.text(), b.content.separator())));
        drop(state);
        if text.is_empty() { return false; }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    pub fn clear(&self, window: &mut Window) {
        if self.state.borrow_mut().clear() { window.refresh(); }
    }

    /// Select just the document under this element, excluding chrome and mail headers.
    pub fn select_document(&self, id: ElementId, window: &mut Window) -> bool {
        let mut state = self.state.borrow_mut();
        let inside = |b: &Block| b.id.contains(&id);
        let Some(first) = state.blocks.iter().position(inside) else { return false };
        let last = state.blocks.iter().rposition(inside).unwrap();
        let len = state.blocks[last].content.text().len();
        state.span = Some(Span::all(first, last, len));
        state.dragging = false;
        window.refresh();
        true
    }

    fn select_all(&self, window: &mut Window) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(span) = &state.span else { return false };
        let block = span.anchor.block;
        let document = ElementId::from(crate::text::DOCUMENT);
        if state.blocks[block].id.contains(&document) {
            drop(state);
            return self.select_document(document, window);
        }
        let len = state.blocks[block].content.text().len();
        state.span = Some(Span::all(block, block, len));
        state.dragging = false;
        window.refresh();
        true
    }

    fn register(&self, id: &GlobalElementId, hit: Hitbox, content: Content) -> Registration {
        let mut state = self.state.borrow_mut();
        let index = state.blocks.len();
        state.blocks.push(Block { id: id.clone(), hit, content });
        Registration { state: self.state.clone(), index }
    }

    pub fn register_block(&self, id: &GlobalElementId, hit: Hitbox, block: Rc<dyn TextBlock>) -> Registration {
        self.register(id, hit, Content::Custom(block))
    }

    /// How many blocks this frame has so far, and a copy of those after the first `from`.
    pub(crate) fn len(&self) -> usize { self.state.borrow().blocks.len() }
    pub(crate) fn since(&self, from: usize) -> Vec<Block> { self.state.borrow().blocks[from..].to_vec() }

    /// Blocks of an earlier frame that are out of sight now and were not laid out again. They keep their place in the reading
    /// order, for Select All, Copy and the jump to a footnote.
    pub(crate) fn keep(&self, blocks: &[Block], moved: Point<Pixels>, mask: &ContentMask<Pixels>) {
        self.state.borrow_mut().blocks.extend(blocks.iter().map(|b| {
            let mut b = b.clone();
            b.hit.bounds.origin += moved;
            b.hit.content_mask = mask.clone();
            b
        }));
    }

    /// The blocks after the first `from` for a screen reader: the nodes their own elements would give it, without their layout.
    pub(crate) fn read_out(&self, from: usize, window: &mut Window, cx: &mut App) {
        for index in from..self.len() {
            let (id, bounds) = {
                let b = &self.state.borrow().blocks[index];
                (b.id.last().cloned(), b.hit.bounds)
            };
            let mut node = Unseen { id, size: bounds.size, text: Registration { state: self.state.clone(), index } }.into_any_element();
            node.layout_as_root(AvailableSpace::min_size(), window, cx);
            node.prepaint_at(bounds.origin, window, cx);
        }
    }

    fn begin(&self, block: usize, p: Point<Pixels>, clicks: usize, shift: bool, window: &mut Window) {
        self.state.borrow_mut().press(block, p, clicks, shift);
        window.refresh();
    }

    fn listeners(&self, window: &mut Window) {
        let selection = self.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if e.button != MouseButton::Left || !Bounds::new(Point::default(), window.viewport_size()).contains(&e.position) { return; }
            if phase.capture() {
                if !e.modifiers.shift || !selection.is_selectable_at(e.position, window) { selection.clear(window); }
                return;
            }
            let hit = selection.state.borrow().hit(e.position, window);
            if let Some(block) = hit {
                selection.begin(block, e.position, e.click_count, e.modifiers.shift, window);
                window.focus(&selection.focus, cx);
                cx.stop_propagation();
            }
        });
        let selection = self.clone();
        window.on_mouse_event(move |e: &LongPressEvent, phase, window, cx| {
            if !phase.bubble() || e.phase != TouchPhase::Started { return; }
            let hit = selection.state.borrow().blocks.iter().rposition(|b| {
                b.hit.bounds.contains(&e.position) && b.hit.is_hovered_at(e.position, window) && b.content.contains(e.position)
            });
            if let Some(block) = hit {
                selection.begin(block, e.position, 2, false, window);
                window.focus(&selection.focus, cx);
                selection.state.borrow_mut().dragging = false;
                cx.stop_propagation();
            }
        });
        // A control may consume the release (#1518), or Windows may take it
        // during a move. End the gesture before a child can stop propagation.
        let selection = self.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, _| {
            if !phase.capture() { return; }
            let mut state = selection.state.borrow_mut();
            if !state.dragging { return; }
            if e.pressed_button != Some(MouseButton::Left) {
                state.dragging = false;
            } else {
                if state.drag(e.position) { window.refresh(); }
                drop(state);
                selection.scroll(e.position, window);
            }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |_: &ScrollEvent, phase, _, _| {
            let mut state = state.borrow_mut();
            if !state.dragging { return; }
            if phase.capture() { state.scrolled = true; }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, _| {
            if phase.capture() { state.borrow_mut().dragging = false; }
        });
        let state = self.state.clone();
        window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
            if phase.capture() { state.borrow_mut().dragging = false; }
        });
    }

    fn scroll(&self, p: Point<Pixels>, window: &mut Window) {
        let mut state = self.state.borrow_mut();
        if state.scroll_pending || !state.dragging { return; }
        let Some(span) = &state.span else { return };
        let hit = &state.blocks[span.head.block].hit;
        let view = hit.content_mask.bounds;
        let edge = tokens::selection::SCROLL_EDGE;
        let inset = tokens::BORDER;
        if view.size.height <= edge * 2. || view.size.width <= inset * 2. { return; }
        let dy = scroll_delta(p.y, view.top(), view.bottom(), edge);
        if dy == px(0.) { return; }
        let pos = point(p.x.clamp(view.left() + inset, view.right() - inset), p.y.clamp(view.top() + inset, view.bottom() - inset));
        let before = hit.bounds.origin;
        let block = span.head.block;
        state.scroll_pending = true;
        let selection = self.clone();
        window.on_next_frame(move |window, cx| {
            let current = selection.state.borrow().pointer;
            if !selection.state.borrow().dragging || current != p {
                selection.state.borrow_mut().scroll_pending = false;
                selection.scroll(current, window);
                return;
            }
            window.dispatch_event(ScrollEvent { position: pos, delta: ScrollDelta::Pixels(point(px(0.), dy)), ..Default::default() }.to_platform_input(), cx);
            window.on_next_frame(move |window, _| {
                let mut state = selection.state.borrow_mut();
                state.scroll_pending = false;
                let current = state.pointer;
                if !state.dragging || (current == p && state.blocks.get(block).is_none_or(|b| b.hit.bounds.origin == before)) { return; }
                drop(state);
                selection.scroll(current, window);
            });
        });
    }
}

fn scroll_delta(y: Pixels, top: Pixels, bottom: Pixels, edge: Pixels) -> Pixels {
    (top + edge - y).clamp(px(0.), edge) - (y - bottom + edge).clamp(px(0.), edge)
}

pub struct Registration {
    state: Rc<RefCell<State>>,
    index: usize,
}

impl Registration {
    pub fn accessible(&self, builder: &mut A11ySubtreeBuilder) {
        let range = self.range().unwrap_or_default();
        let state = self.state.borrow();
        let text = state.blocks[self.index].content.text();
        input::text_runs(builder, text, range.start, range.end, text.len() <= 1024 * 1024, None);
    }

    pub fn range(&self) -> Option<Range<usize>> {
        let state = self.state.borrow();
        let text = state.blocks.get(self.index)?.content.text();
        let range = state.span.as_ref()?.range(self.index, text.len())?;
        text.get(range.clone()).map(|_| range)
    }
}

/// A block out of sight, as the accessibility tree has it (see [`Selection::read_out`]).
struct Unseen {
    id: Option<ElementId>,
    size: Size<Pixels>,
    text: Registration,
}

impl Element for Unseen {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> { self.id.clone() }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }
    fn a11y_role(&self) -> Option<Role> { Some(Role::Document) }
    fn a11y_synthetic_children(&mut self, _: &mut (), builder: &mut A11ySubtreeBuilder) { self.text.accessible(builder); }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size = self.size.map(Into::into);
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut Window, _: &mut App) {}
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), _: &mut Window, _: &mut App) {}
}

// Only the two active endpoints survive the frame. Keep their identity and
// text until prepaint finishes so a new page cannot inherit an old range.
pub struct Previous([(GlobalElementId, Content, usize); 2]);

impl Element for Selection {
    type RequestLayoutState = ();
    type PrepaintState = Option<Previous>;

    fn id(&self) -> Option<ElementId> { None }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Option<Previous> {
        window.set_focus_handle(&self.focus, cx);
        let mut state = self.state.borrow_mut();
        let previous = state.span.as_ref().map(|s| Previous([&s.anchor, &s.head].map(|end| {
            let b = &state.blocks[end.block];
            (b.id.clone(), b.content.clone(), end.block)
        })));
        state.blocks.clear();
        previous
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), previous: &mut Option<Previous>, window: &mut Window, _: &mut App) {
        let mut state = self.state.borrow_mut();
        if let Some(Previous(old)) = previous.take() {
            let [anchor, head] = old.map(|(id, content, hint)| {
                // The block usually sits where it sat last frame; check there
                // first, with the full scan kept for when things moved.
                if state.blocks.get(hint).is_some_and(|b| b.id == id && b.content.same_text(&content)) {
                    Some(hint)
                } else {
                    state.blocks.iter().position(|b| b.id == id && b.content.same_text(&content))
                }
            });
            if let (Some(a), Some(b), Some(s)) = (anchor, head, state.span.as_mut()) {
                s.anchor.block = a;
                s.head.block = b;
            } else {
                state.clear();
            }
        }
        if state.blocks.is_empty() { return; }
        if std::mem::take(&mut state.scrolled) {
            let p = state.pointer;
            state.drag(p);
        }
        drop(state);
        self.listeners(window);
        if self.viewer || !self.focus.is_focused(window) { return; }
        window.set_key_context(KeyContext::parse("RfSelection").unwrap());
        let selection = self.clone();
        window.on_action(TypeId::of::<CopyText>(), move |_, phase, _, cx| {
            if phase.bubble() && !selection.copy(cx) { cx.propagate(); }
        });
        let selection = self.clone();
        window.on_action(TypeId::of::<SelectText>(), move |_, phase, window, cx| {
            if phase.bubble() && !selection.select_all(window) { cx.propagate(); }
        });
    }
}

/// A literal string with optional emphasis on the inline disclosure link.
/// GPUI lays it out once. The same layout handles hits and selection paint.
pub struct SelectableText {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    link: Option<usize>,
}

impl SelectableText {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self { id: id.into(), styled: StyledText::new(text.clone()), text, link: None }
    }

    pub fn link_from(mut self, start: usize, color: Hsla) -> Self {
        if start < self.text.len() && self.text.is_char_boundary(start) {
            self.link = Some(start);
            self.styled = self.styled.with_highlights([(start..self.text.len(), HighlightStyle {
                color: Some(color),
                underline: Some(UnderlineStyle { color: Some(color), thickness: tokens::BORDER, wavy: false }),
                ..Default::default()
            })]);
        }
        self
    }
}

impl Element for SelectableText {
    type RequestLayoutState = ();
    type PrepaintState = Registration;

    fn id(&self) -> Option<ElementId> { Some(self.id.clone()) }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> { None }
    fn a11y_role(&self) -> Option<Role> { Some(Role::Document) }

    fn a11y_synthetic_children(&mut self, registration: &mut Registration, builder: &mut A11ySubtreeBuilder) {
        registration.accessible(builder);
    }

    fn request_layout(&mut self, id: Option<&GlobalElementId>, inspector: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        self.styled.request_layout(id, inspector, window, cx)
    }

    fn prepaint(&mut self, id: Option<&GlobalElementId>, inspector: Option<&InspectorElementId>, bounds: Bounds<Pixels>, layout: &mut (), window: &mut Window, cx: &mut App) -> Registration {
        self.styled.prepaint(id, inspector, bounds, layout, window, cx);
        let hit = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        Selection::for_window(window, cx).register(id.unwrap(), hit, Content::Plain(self.text.clone(), self.styled.layout().clone()))
    }

    fn paint(&mut self, id: Option<&GlobalElementId>, inspector: Option<&InspectorElementId>, bounds: Bounds<Pixels>, layout: &mut (), registration: &mut Registration, window: &mut Window, cx: &mut App) {
        let shaped = self.styled.layout();
        let state = registration.state.borrow();
        let hit = &state.blocks[registration.index].hit;
        if hit.is_hovered(window) && let Ok(byte) = shaped.index_for_position(window.mouse_position()) {
            let link = self.link.is_some_and(|start| byte >= start);
            window.set_cursor_style(if link { CursorStyle::PointingHand } else { CursorStyle::IBeam }, hit);
        }
        if let Some(range) = registration.range() {
            paint_range(shaped, &self.text, range, cx.global::<Theme>().selection(), window);
        }
        self.styled.paint(id, inspector, bounds, layout, &mut (), window, cx);
    }
}

fn paint_range(layout: &TextLayout, text: &str, range: Range<usize>, color: Hsla, window: &mut Window) {
    let bounds = layout.bounds();
    let clip = window.content_mask().bounds;
    let h = layout.line_height();
    let align = window.text_style().text_align;
    let align = if window.is_layout_rtl() { mirrored_text_align(align) } else { align };
    let mut y = bounds.top();
    let mut start = 0;
    for line in layout.line_layouts() {
        if start >= range.end || y >= clip.bottom() { break; }
        let bottom = y + h * line.row_count();
        let end = start + line.len();
        if end >= range.start && bottom > clip.top() {
            let a = range.start.saturating_sub(start);
            let b = range.end.min(end) - start;
            let rtl = text.get(start..end).is_some_and(|s| !s.is_ascii() && input::has_rtl(s));
            let placed = line.placed(h, align, bounds.size.width);
            if rtl {
                for (i, row) in line.rows().enumerate() {
                    let glyphs = row.runs().flat_map(|(_, g)| g.iter()).map(|g| (g.index, g.position.x - row.start_x()));
                    let left = bounds.left() + match align {
                        TextAlign::Right => bounds.size.width - row.width(),
                        TextAlign::Center => (bounds.size.width - row.width()) / 2.,
                        _ => px(0.),
                    };
                    input::Edges::new(glyphs, row.width()).spans(a..b, |x| {
                        window.paint_quad(fill(Bounds::new(point(left + x.start, y + h * i), size(x.end - x.start, h)), color));
                    });
                }
            } else {
                let mut from = a;
                for to in line.wrap_boundaries().iter().map(|w| line.runs()[w.run_ix].glyphs[w.glyph_ix].index)
                    .filter(|&at| a < at && at < b).chain([b]) {
                    if let (Some(left), Some(right)) = (placed.position_for_index(from, WrapAffinity::Downstream), placed.position_for_index(to, WrapAffinity::Upstream)) {
                        let rect = Bounds::new(point(bounds.left(), y) + left, size((right.x - left.x).max(tokens::BORDER), h));
                        window.paint_quad(fill(rect, color));
                    }
                    from = to;
                }
            }
        }
        start = end + 1;
        y = bottom;
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, End, Span, distance, nearest_block, plain_unit, point, px, scroll_delta, tokens};

    #[test]
    fn a_drag_copies_in_reading_order_even_when_it_goes_backwards() {
        let a = End { block: 1, bytes: 2..2 };
        let b = End { block: 3, bytes: 4..4 };
        for (anchor, head) in [(a.clone(), b.clone()), (b, a)] {
            let s = Span { anchor, head, clicks: 1 };
            assert_eq!(s.range(0, 5), None);
            assert_eq!(s.range(1, 5), Some(2..5));
            assert_eq!(s.range(2, 5), Some(0..5));
            assert_eq!(s.range(3, 5), Some(0..4));
            assert_eq!(s.range(4, 5), None);
        }
    }

    #[test]
    fn clipboard_uses_source_bytes_and_separates_blocks_once() {
        let s = Span { anchor: End { block: 2, bytes: 4..4 }, head: End { block: 0, bytes: 2..2 }, clicks: 1 };
        let blocks = ["a Şule", r"C:\one * two", "שלום", "ignored"];
        assert_eq!(s.copy(blocks.into_iter().map(|s| (s, "\n"))), "Şule\nC:\\one * two\nשל");
        assert_eq!(s.copy(["x", "y", "z"].into_iter().map(|s| (s, "\n"))), "y");
    }

    #[test]
    fn choose_the_nearest_cell_on_the_pointer_row() {
        let rect = |x, y| Bounds::from_corners(point(px(x), px(y)), point(px(x + 10.), px(y + 10.)));
        let p = point(px(12.), px(5.));
        assert!(distance(rect(14., 0.), p) < distance(rect(10., 12.), p));
        assert!(distance(rect(14., 0.), p) < distance(rect(22., 0.), p));
        assert!(!tokens::selection::dragged(point(px(-3.), px(3.))));
        assert!(tokens::selection::dragged(point(px(0.), px(-4.))));
    }

    #[test]
    fn nearest_block_keeps_the_first_of_a_tie() {
        let rect = |y: f32| Bounds::from_corners(point(px(0.), px(y)), point(px(100.), px(y + 20.)));
        let mask = Bounds::from_corners(point(px(0.), px(0.)), point(px(800.), px(1000.)));
        let blocks = [(rect(0.), mask), (rect(24.), mask), (rect(48.), mask)];
        // In the gap, both neighbours are 2px away: the first one wins.
        assert_eq!(nearest_block(blocks.iter().copied(), point(px(50.), px(22.))), Some(0));
        assert_eq!(nearest_block(blocks.iter().copied(), point(px(50.), px(58.))), Some(2));
        // Overlapping blocks both holding the pointer: the first one wins.
        let over = [(rect(0.), mask), (rect(0.), mask)];
        assert_eq!(nearest_block(over.iter().copied(), point(px(50.), px(10.))), Some(0));
        // A block the mask cuts out entirely is not a candidate.
        let cut = Bounds::from_corners(point(px(0.), px(30.)), point(px(800.), px(1000.)));
        let masked = [(rect(0.), cut), (rect(48.), mask)];
        assert_eq!(nearest_block(masked.iter().copied(), point(px(50.), px(10.))), Some(1));
    }

    #[test]
    fn a_picture_stays_in_its_sentence_and_cells_paste_in_columns() {
        let blocks = [("See ", "\n"), ("logo", ""), (" here", ""), ("رأس", "\n"), ("Price", "\t")];
        assert_eq!(Span::all(0, 4, 5).copy(blocks.into_iter()), "See logo here\nرأس\tPrice");
    }

    #[test]
    fn empty_table_cells_occupy_columns_even_in_reverse() {
        let cells = [("", "\n"), ("b", "\t"), ("", "\t"), ("d", "\t"), ("", "\t")];
        let mut span = Span::all(0, 4, 0);
        std::mem::swap(&mut span.anchor, &mut span.head);
        assert_eq!(span.copy(cells.into_iter()), "\tb\t\td\t");
    }

    #[test]
    fn shift_after_select_all_moves_only_the_far_end() {
        let mut span = Span::all(1, 1, 9);
        assert_eq!(span.range(1, 9), Some(0..9));
        span.head.bytes = 4..4;
        assert_eq!(span.range(1, 9), Some(0..4));
        assert_eq!(Span::all(1, 2, 2).copy(["skip", "one", "two"].into_iter().map(|s| (s, "\n"))), "one\ntw");
    }

    #[test]
    fn word_drag_keeps_the_anchor_and_never_slices_a_shorter_replacement() {
        let mut s = Span { anchor: End { block: 0, bytes: 3..7 }, head: End { block: 0, bytes: 0..2 }, clicks: 2 };
        assert_eq!(s.range(0, 12), Some(0..7));
        s.head.bytes = 8..12;
        assert_eq!(s.range(0, 12), Some(3..12));
        assert_eq!(s.range(0, 8), None);
        s.anchor.bytes = 2..2;
        s.head.bytes = 2..2;
        assert_eq!(s.range(0, 12), None);
    }

    #[test]
    fn clicks_respect_unicode_and_hard_breaks() {
        let text = "Şule\nשלום e\u{301}";
        assert_eq!(&text[plain_unit(text, 2, 2)], "Şule");
        assert_eq!(&text[plain_unit(text, 8, 2)], "שלום");
        assert_eq!(&text[plain_unit(text, text.len(), 2)], "e\u{301}");
        assert_eq!(&text[plain_unit(text, 8, 3)], "שלום e\u{301}");
        assert_eq!(plain_unit("", 0, 2), 0..0);
        assert_eq!(plain_unit("a\n\nb", 2, 3), 2..2);
    }

    #[test]
    fn only_the_edges_scroll_and_the_speed_is_bounded() {
        let delta = |y| scroll_delta(px(y), px(10.), px(110.), px(20.));
        assert_eq!(delta(24.), px(6.));
        assert_eq!(delta(32.), px(0.));
        assert_eq!(delta(97.), px(-7.));
        assert_eq!(delta(200.), px(-20.));
    }
}
