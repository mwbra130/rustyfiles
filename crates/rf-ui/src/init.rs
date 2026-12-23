//! Install the window controls once, before the application's own shortcuts.

use crate::{input, keys, root, selection};
use gpui::{App, KeyBinding};

#[derive(Clone, Copy)]
pub enum Interface {
    Workspace,
    Viewer,
}

pub fn init(cx: &mut App, interface: Interface) {
    // A single keymap update also queues just one window refresh.
    cx.bind_keys(bindings(interface));
    if let Interface::Workspace = interface {
        root::observe_tab(cx);
    }
}

fn bindings(interface: Interface) -> impl Iterator<Item = KeyBinding> {
    // DirectLook owns the preview's focus and routes Copy and Select All to
    // the active viewer. Only its editable fields need a key context here.
    let window = matches!(interface, Interface::Workspace).then(|| {
        root::bindings().into_iter().chain(keys::bindings()).chain(selection::bindings())
    });
    window.into_iter().flatten().chain(input::bindings())
}

#[cfg(test)]
mod tests {
    use super::{Interface, bindings};
    use gpui::{KeyContext, Keymap, Keystroke, OperatingSystem};

    fn action(map: &Keymap, key: &str, contexts: &[&str]) -> Option<&'static str> {
        let key = Keystroke::parse_with_os(key, OperatingSystem::Windows).unwrap();
        let stack: Vec<_> = contexts.iter().map(|s| KeyContext::parse(s).unwrap()).collect();
        map.bindings_for_input(&[key], &stack).0.first().map(|b| b.action().name())
    }

    #[test]
    fn the_nearest_control_handles_navigation_and_copy() {
        let map = Keymap::new(bindings(Interface::Workspace).collect());
        assert_eq!(action(&map, "tab", &["RfRoot"]), Some("rf_root::NextStop"));
        assert_eq!(action(&map, "shift-tab", &["RfRoot", "RfDialog"]), Some("rf_field::PreviousField"));
        assert_eq!(action(&map, "ctrl-c", &["RfRoot", "RfSelection"]), Some("rf_selection::CopyText"));
        assert_eq!(action(&map, "ctrl-c", &["RfRoot", "RfSelection", "Input RfField"]), Some("rf_field::Edit"));
    }

    #[test]
    fn the_viewer_keeps_its_own_document_keys() {
        let map = Keymap::new(bindings(Interface::Viewer).collect());
        assert_eq!(action(&map, "ctrl-a", &["RfSelection"]), None);
        assert_eq!(action(&map, "tab", &["RfRoot"]), None);
        assert_eq!(action(&map, "ctrl-a", &["Input RfField"]), Some("rf_field::Edit"));
        assert_eq!(action(&map, "tab", &["Input RfField"]), Some("rf_field::NextField"));
    }
}
