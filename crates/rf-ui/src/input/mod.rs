//! Plain text fields. One entity owns editing, platform input and the shaped text
//! for a field, including when rename moves between list and tile layouts.

mod accessibility;
mod field;
mod keys;
mod layout;
mod multiple;
mod state;
mod textarea;
mod visual;

pub(crate) use accessibility::text_runs;

use gpui::{Entity, EventEmitter, FocusHandle, Focusable, Pixels, SharedString, Subscription, Task};
use std::ops::Range;
use std::time::Instant;

use textarea::Rows;

pub use field::Input;
pub use keys::{Edit, NextField, PreviousField, step, word_at};
pub(crate) use keys::bindings;
pub use layout::{grapheme_stop, inset, reveal};
pub use textarea::Textarea;
pub use visual::{Edges, first_strong_is_rtl, has_rtl};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    Focus,
    Blur,
    Change,
    /// The text has a Korean syllable in it that the input method is still composing, or had one until Backspace took it apart.
    /// `Change` follows when it is done. Only for search boxes, which then read `search_text`: a field that checks its text or writes
    /// into it waits for `Change`.
    Composing,
    PressEnter { secondary: bool, shift: bool },
}

impl InputEvent {
    /// Whether a search box has something new to search for.
    pub fn changes_search(&self) -> bool {
        matches!(self, InputEvent::Change | InputEvent::Composing)
    }
}

#[derive(Clone, Default)]
struct Value {
    text: SharedString,
    /// The text's length in UTF-16 units, worked out on first ask and kept until the text is replaced
    /// through `set_text` (the only way it changes). Equal to the byte length exactly when the text is
    /// ASCII, so this one number answers both IME questions without rescanning the text.
    units: std::cell::Cell<Option<usize>>,
    anchor: usize,
    head: usize,
    extra: Option<Box<[(usize, usize)]>>,
}

struct Composition {
    before: Value,
    marked: Range<usize>,
}

#[derive(Clone, Copy, PartialEq)]
struct ImeTarget {
    anchor: gpui::Bounds<Pixels>,
    caret: gpui::Bounds<Pixels>,
    scale: u32,
}

pub struct InputState {
    focus: FocusHandle,
    _listeners: [Subscription; 3],
    value: Value,
    placeholder: SharedString,
    rows: Option<Rows>,
    masked: bool,
    menu_enabled: bool,
    composition: Option<Composition>,
    /// Waits until the typing rests, then sends `Composing`.
    settling: Option<Task<()>>,
    /// `Composing` was sent since the last `Change`.
    told: bool,
    undo: Vec<Value>,
    redo: Vec<Value>,
    /// What the last edit took out of the text; `None` when that is not known (undo, several carets).
    replaced: Option<SharedString>,
    typing: Option<Instant>,
    layout: Option<layout::Layout>,
    ime_target: Option<ImeTarget>,
    visual_path: std::cell::OnceCell<Vec<usize>>,
    scroll: gpui::Point<Pixels>,
    reveal: bool,
    goal_x: Option<Pixels>,
    dragging: bool,
    thumb_grab: Option<Pixels>,
    blink: Option<Task<()>>,
    caret_visible: bool,
}

impl EventEmitter<InputEvent> for InputState {}

impl Focusable for InputState {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

type Menu = fn(&Entity<InputState>, gpui::Point<Pixels>, &mut gpui::Window, &mut gpui::App);
