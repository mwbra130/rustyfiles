//! Linux: the files rustyfiles copies or cuts go on the desktop's clipboard too, and files another program copied (Files, Dolphin,
//! a file chooser) can be pasted here. rf-linux's `clipboard` keeps what a paste takes inside the app, with its copy or cut; this
//! puts it on GPUI's clipboard, which offers it to other programs as a file list, and reads a file list from there back.

use std::path::PathBuf;

use gpui::{App, ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths};

/// Marks the item rustyfiles puts on the clipboard: read back (GPUI gives its own item back whole), it is told from another
/// program's, whose files would otherwise look the same.
const OURS: &str = "rustyfiles-files";

/// Puts `paths` on the desktop's clipboard: the files, and their paths as text (one a line) for a program that takes text only.
/// A cut goes out as a copy: no other program is told to move the files, so none can lose them.
pub(crate) fn publish(paths: &[PathBuf], cx: &App) {
    if paths.is_empty() {
        return;
    }
    let text = paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("\n");
    cx.write_to_clipboard(ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().cloned().collect())),
            ClipboardEntry::String(ClipboardString { text, metadata: Some(OURS.to_string()) }),
        ],
    });
    rf_win::clipboard::published();
}

/// Reads the desktop's clipboard and, when another program holds it, tells rf-linux which files it has (see
/// `rf_win::clipboard::from_desktop`). True when that changed what a paste takes. Called when the user pastes or opens a menu
/// with Paste in it: a read waits for the program that holds the clipboard (GPUI reads it on this thread, at most a few seconds),
/// so it is not done on every switch to the window.
pub(crate) fn pull(cx: &App) -> bool {
    let Some(item) = cx.read_from_clipboard() else {
        return rf_win::clipboard::from_desktop(&[]);
    };
    let mut paths = Vec::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(s) if s.metadata.as_deref() == Some(OURS) => return false,
            ClipboardEntry::ExternalPaths(p) if paths.is_empty() => paths = p.paths().to_vec(),
            _ => {}
        }
    }
    rf_win::clipboard::from_desktop(&paths)
}
