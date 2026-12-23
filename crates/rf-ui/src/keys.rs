//! A dialog handles only keys left over after the field has handled editing and IME.

use gpui::KeyBinding;
use crate::input::{NextField, PreviousField};

pub(crate) const CONTEXT: &str = "RfDialog";

pub(crate) fn bindings() -> [KeyBinding; 2] {
    // The same actions reach us from a field and from the buttons between fields.
    [
        KeyBinding::new("tab", NextField, Some(CONTEXT)),
        KeyBinding::new("shift-tab", PreviousField, Some(CONTEXT)),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Cancel,
    Submit,
}

pub(crate) fn answer(key: &str, modified: bool, held: bool, default: bool) -> Option<Answer> {
    match key {
        "escape" if !modified => Some(Answer::Cancel),
        "enter" if default && !modified && !held => Some(Answer::Submit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_fresh_plain_enter_in_a_field_submits() {
        assert_eq!(answer("enter", false, false, true), Some(Answer::Submit));
        assert_eq!(answer("enter", true, false, true), None);
        assert_eq!(answer("enter", false, true, true), None);
        for key in ["space", "left", "right", "up", "down"] {
            assert_eq!(answer(key, false, false, true), None);
        }
    }

    #[test]
    fn buttons_keep_their_own_activation_and_escape_cancels_from_anywhere() {
        for key in ["enter", "space"] {
            assert_eq!(answer(key, false, false, false), None);
        }
        for field in [true, false] {
            assert_eq!(answer("escape", false, false, field), Some(Answer::Cancel));
        }
    }
}
