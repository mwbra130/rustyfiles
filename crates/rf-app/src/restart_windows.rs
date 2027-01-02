//! The windows that were open when rustyfiles restarted itself, for an update or on "Restart rustyfiles": the next start opens every
//! one of them again, with its tabs, whatever "When rustyfiles starts" says (issue 5132).
//!
//! WHY a file of its own: the settings keep ONE window's tabs, the last session. Each window wrote its own over the one before, so
//! only one came back, and with "Open specific pages" or "Open a new tab" not even that one. That setting is about a start the user
//! makes; after a restart the user expects to be where they were.
//!
//! The file is used once: the start that reads it removes it.

use std::path::{Path, PathBuf};

use gpui::App;

use crate::settings::NamedSession;

const FILE: &str = "windows-after-restart.json";
const SESSION_FILE: &str = "session-windows.json";

/// A restart takes seconds, an update a minute or two. Older than this, the file is from a restart that never came to its start, and
/// the windows of another day must not open by themselves.
const KEPT_MS: i64 = 60 * 60 * 1000;

/// One window: its tabs, and where it stood (as `Settings::window` and `Settings::window_display` keep it).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct SavedWindow {
    pub session: NamedSession,
    pub bounds: Option<[f32; 5]>,
    pub display: Option<(String, [f32; 2])>,
    /// It was opened for an archive, and its size is not the folder windows' (issue 8608).
    pub archive: bool,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Saved {
    at_ms: i64,
    windows: Vec<SavedWindow>,
}

fn file() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(FILE))
}

fn session_file() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(SESSION_FILE))
}

/// Writes down the open windows when quitting with "Continue where you left off" enabled, so more than one window comes back
/// after a quit or PC restart (issue 8382). With zero or one window, any old file is removed and the normal single-window
/// session in settings.toml is used.
pub(crate) fn remember_session(cx: &mut App) {
    let Some(path) = session_file() else { return };
    let keep = cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.startup == crate::settings::StartupPref::Continue);
    let windows = if keep { crate::workspace::windows_to_save(cx) } else { Vec::new() };
    let to_write = if windows.len() > 1 { windows } else { Vec::new() };
    if let Err(e) = write(&path, to_write, chrono::Utc::now().timestamp_millis()) {
        log::warn!("session: the open windows were not written down: {e}");
    }
}

/// The windows of a restart, or else those of the last quit. Says how many were opened.
pub(crate) fn reopen_all(cx: &mut App) -> usize {
    match reopen(cx) {
        0 => reopen_session(cx),
        n => {
            // (a restart writes both files: the other one must not bring these windows back at a later start)
            forget_session();
            n
        }
    }
}

/// Lets the windows of the last quit go: this start does not open them, and a later one must not either.
pub(crate) fn forget_session() {
    if let Some(path) = session_file() {
        let _ = take_with_age(&path, 0, None);
    }
}

/// Opens the windows saved by [`remember_session`] when "Continue where you left off" is enabled, and says how many there were.
pub(crate) fn reopen_session(cx: &mut App) -> usize {
    let windows = session_file().map(|p| take_with_age(&p, 0, None)).unwrap_or_default();
    if !cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.startup == crate::settings::StartupPref::Continue) {
        return 0;
    }
    windows.into_iter().filter(|w| crate::open_saved_window(w.clone(), cx)).count()
}

/// Writes down the open windows. Called right before a restart, on the interface thread: the process is about to end.
pub(crate) fn remember(cx: &mut App) {
    let windows = crate::workspace::windows_to_save(cx);
    let Some(path) = file() else { return };
    if let Err(e) = write(&path, windows, chrono::Utc::now().timestamp_millis()) {
        log::warn!("restart: the open windows were not written down: {e}");
    }
}

/// The restart did not happen: the windows are still open, and a later start must not open them once more.
#[cfg(windows)]
pub(crate) fn forget() {
    if let Some(path) = file() {
        let _ = std::fs::remove_file(path);
    }
}

/// Opens the windows of the restart that led to this start, and says how many there were.
pub(crate) fn reopen(cx: &mut App) -> usize {
    let windows = file().map(|p| take(&p, chrono::Utc::now().timestamp_millis())).unwrap_or_default();
    windows.into_iter().filter(|w| crate::open_saved_window(w.clone(), cx)).count()
}

fn write(path: &Path, windows: Vec<SavedWindow>, at_ms: i64) -> std::io::Result<()> {
    if windows.is_empty() {
        // (nothing open: an older file must not speak for this restart)
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_vec(&Saved { at_ms, windows })?)
}

/// The windows in the file, which is removed first: windows that stop rustyfiles from starting must not be tried at every start.
fn take(path: &Path, now_ms: i64) -> Vec<SavedWindow> {
    take_with_age(path, now_ms, Some(KEPT_MS))
}

fn take_with_age(path: &Path, now_ms: i64, max_age_ms: Option<i64>) -> Vec<SavedWindow> {
    let Ok(bytes) = std::fs::read(path) else { return Vec::new() };
    if let Err(e) = std::fs::remove_file(path) {
        log::warn!("restart: {} could not be removed, its windows are not opened: {e}", path.display());
        return Vec::new();
    }
    let saved: Saved = serde_json::from_slice(&bytes).unwrap_or_default();
    if let Some(max_age) = max_age_ms
        && (now_ms - saved.at_ms).abs() > max_age
    {
        return Vec::new();
    }
    saved.windows.into_iter().filter(|w| !w.session.tabs.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty folder of this test's own, removed when it ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("rf-restart-windows-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn window(tabs: &[&str]) -> SavedWindow {
        SavedWindow {
            session: NamedSession { tabs: tabs.iter().map(|t| t.to_string()).collect(), active: tabs.len().saturating_sub(1), ..Default::default() },
            bounds: Some([-1200., 40.5, 900., 600., 1.]),
            display: Some(("a-display".into(), [80., 40.5])),
            archive: true,
        }
    }

    #[test]
    fn every_window_comes_back_once() {
        let dir = Folder::new();
        // (a first restart may come before the folder is there)
        let path = dir.0.join("rustyfiles").join(FILE);
        // ("" is Home)
        let open = vec![window(&["C:\\Work", "D:\\Photos"]), window(&[""])];
        write(&path, open.clone(), 1_000).unwrap();
        assert_eq!(take(&path, 61_000), open, "in their order, the one in front last");
        assert!(!path.exists());
        assert!(take(&path, 61_000).is_empty(), "the start after that one opens as the setting says");
    }

    #[test]
    fn an_old_or_damaged_file_opens_nothing_and_is_gone() {
        let dir = Folder::new();
        let path = dir.0.join(FILE);
        write(&path, vec![window(&["C:\\"])], 0).unwrap();
        assert!(take(&path, KEPT_MS + 1).is_empty());
        assert!(!path.exists());
        std::fs::write(&path, "{\"at_ms\": 5, \"windows\": [{").unwrap();
        assert!(take(&path, 5).is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn a_restart_with_no_window_open_leaves_no_file() {
        let dir = Folder::new();
        let path = dir.0.join(FILE);
        write(&path, Vec::new(), 1).unwrap();
        write(&path, vec![window(&["C:\\"])], 1).unwrap();
        write(&path, Vec::new(), 2).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn session_windows_do_not_expire_after_an_hour() {
        let dir = Folder::new();
        let path = dir.0.join(SESSION_FILE);
        let open = vec![window(&["C:\\One"]), window(&["D:\\Two"])];
        write(&path, open.clone(), 0).unwrap();
        assert_eq!(take_with_age(&path, KEPT_MS * 10, None), open);
        assert!(!path.exists());
    }
}
