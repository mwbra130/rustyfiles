//! Settings › Advanced › "Let scripts read the open folders" (issue 690): the open windows, their tabs, each tab's folder and selection,
//! for the user's own scripts and launchers, read-only and off by default. The pipe is `rf_win::statepipe`; `rustyfiles --state` asks
//! it and prints the answer:
//!
//! ```json
//! {"version":1,"windows":[{"hwnd":"123456","pid":4242,"active":true,"active_tab":0,"tabs":[{"path":"C:\\Users\\me","kind":"folder","selection":["C:\\Users\\me\\a.txt"],"selection_truncated":false,"selection_unavailable":false,"cursor":"C:\\Users\\me\\a.txt"}]}]}
//! ```
//!
//! A tab in dual pane gives its two panes as `path`/`selection` (the active one) and `other_path`/`other_selection`. A tab that is not
//! a folder (Home, the Recycle Bin, a search) has `"kind"` saying so and a `path` of `null` (a search gives the folder it searches).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::App;
use rf_core::history::Location;

/// Whether the switch is on now; the pipe, once started, answers only while it is.
static ON: AtomicBool = AtomicBool::new(false);
/// Whether the pipe was started in this process (it then lives as long as the process).
static STARTED: AtomicBool = AtomicBool::new(false);

/// The most selected paths given per pane: a selection of a whole drive must not make an answer of hundreds of megabytes.
const SELECTION_MOST: usize = 10_000;

/// Follows the setting: the pipe starts the first time it is on, and answers only while it is.
pub fn apply(on: bool, cx: &mut App) {
    ON.store(on, Ordering::Relaxed);
    if !on || STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    // the pipe's thread asks the interface's thread for each answer, and waits for it at most a moment
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<std::sync::mpsc::Sender<String>>();
    let served = rf_win::statepipe::serve(move || {
        if !ON.load(Ordering::Relaxed) {
            return "{\"version\":1,\"enabled\":false}".to_string();
        }
        let (back, answer) = std::sync::mpsc::channel();
        if tx.unbounded_send(back).is_err() {
            return "{\"version\":1,\"error\":\"rustyfiles is closing\"}".to_string();
        }
        answer.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| "{\"version\":1,\"error\":\"rustyfiles did not answer\"}".to_string())
    });
    if !served {
        log::warn!("state API: the pipe could not be started");
        STARTED.store(false, Ordering::Relaxed);
        return;
    }
    cx.spawn(async move |cx| {
        use futures::StreamExt;
        while let Some(back) = rx.next().await {
            let text = cx.update(|cx| json(cx));
            let _ = back.send(text);
        }
    })
    .detach();
}

fn kind_of(l: &Location) -> &'static str {
    match l {
        Location::Home => "home",
        Location::Path(_) => "folder",
        Location::RecycleBin => "recycle_bin",
        Location::Search { .. } => "search",
        Location::Settings => "settings",
        Location::Tag(_) => "tag",
        Location::Library { .. } => "library",
        Location::Shell { .. } => "shell",
        #[allow(unreachable_patterns)]
        _ => "other",
    }
}

fn selection_snapshot(paths: &[PathBuf], selected_count: usize, limit: usize) -> (Vec<String>, bool, bool) {
    let truncated = paths.len() > limit;
    let unavailable = paths.len() < selected_count || paths.iter().any(|p| !p.is_absolute() || p.to_str().is_none());
    let selection = paths.iter().take(limit).map(|p| p.to_string_lossy().into_owned()).collect();
    (selection, truncated, unavailable)
}

/// The state as JSON (see the module docs).
pub fn json(cx: &mut App) -> String {
    use serde_json::{Value, json};
    let active_window = cx.active_window();
    let mut windows: Vec<Value> = Vec::new();
    for (handle, ws) in crate::workspace::open_workspaces(cx) {
        let Some(ws) = ws.upgrade() else { continue };
        let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).unwrap_or(0);
        let w = ws.read(cx);
        if w.is_picker() {
            continue;
        }
        let pane = |v: &gpui::Entity<crate::folder_view::FolderView>, cx: &App| {
            let v = v.read(cx);
            let loc = v.location();
            let path = loc.path().map(|p| p.to_string_lossy().into_owned());
            let paths = v.marked_paths();
            let (selection, truncated, unavailable) = selection_snapshot(&paths, v.selected.len(), SELECTION_MOST);
            (path, kind_of(loc), selection, truncated, unavailable)
        };
        let tabs: Vec<Value> = w
            .tab_panes()
            .into_iter()
            .map(|(active, other)| {
                let (path, kind, selection, truncated, unavailable) = pane(&active, cx);
                let mut t = json!({
                    "path": path,
                    "kind": kind,
                    "selection": selection,
                    "selection_truncated": truncated,
                    "selection_unavailable": unavailable,
                });
                // (the item under the keyboard cursor, apart from what is marked: Total Commander's keys keep the two apart)
                t["cursor"] = json!(active.read(cx).cursor_path().map(|p| p.to_string_lossy().into_owned()));
                if let Some(o) = other {
                    let (op, ok, os, ot, ou) = pane(&o, cx);
                    t["other_path"] = json!(op);
                    t["other_kind"] = json!(ok);
                    t["other_selection"] = json!(os);
                    t["other_selection_truncated"] = json!(ot);
                    t["other_selection_unavailable"] = json!(ou);
                }
                t
            })
            .collect();
        windows.push(json!({
            "hwnd": (hwnd as usize).to_string(),
            "pid": std::process::id(),
            "active": active_window == Some(handle),
            "active_tab": w.active_tab_index(),
            "tabs": tabs,
        }));
    }
    json!({ "version": 1, "windows": windows }).to_string()
}

/// `rustyfiles --state`: prints the running rustyfiles' state and returns the exit code (0: printed; 1: none answered).
pub fn cli_main() -> i32 {
    match rf_win::statepipe::ask(Duration::from_secs(2)) {
        Some(text) => {
            write_out(&text);
            0
        }
        None => {
            write_out("{\"version\":1,\"error\":\"rustyfiles is not running, or Settings > Advanced > 'Let scripts read the open folders' is off\"}");
            1
        }
    }
}

/// Writes a line where the caller can read it: the redirected output when there is one (`rustyfiles --state > s.json`, a pipe into a
/// script), else the console of the terminal that started it (a windowed program has none of its own).
#[cfg(windows)]
pub(crate) fn write_out(text: &str) {
    use std::io::Write;
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn AttachConsole(pid: u32) -> i32;
    }
    const STD_OUTPUT: u32 = -11i32 as u32;
    const PARENT: u32 = u32::MAX;
    let redirected = unsafe { GetStdHandle(STD_OUTPUT) };
    if redirected != 0 && redirected != -1 {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{text}");
        let _ = out.flush();
        return;
    }
    if unsafe { AttachConsole(PARENT) } != 0
        && let Ok(mut con) = std::fs::OpenOptions::new().write(true).open("CONOUT$")
    {
        let _ = writeln!(con, "{text}");
    }
}

#[cfg(not(windows))]
pub(crate) fn write_out(text: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::selection_snapshot;
    use std::path::PathBuf;

    #[test]
    fn selection_snapshot_reports_truncation_and_unavailable_items() {
        let abs = |s: &str| {
            #[cfg(windows)]
            {
                PathBuf::from(format!(r"C:\work\{s}"))
            }
            #[cfg(not(windows))]
            {
                PathBuf::from(format!("/work/{s}"))
            }
        };
        let two = vec![abs("a.txt"), abs("b.txt")];
        let (sel, trunc, unavail) = selection_snapshot(&two, 2, 10);
        assert_eq!(sel.len(), 2);
        assert!(!trunc);
        assert!(!unavail);

        let (sel, trunc, unavail) = selection_snapshot(&two, 2, 1);
        assert_eq!(sel.len(), 1);
        assert!(trunc);
        assert!(!unavail);

        let (_, trunc, unavail) = selection_snapshot(&two, 3, 10);
        assert!(!trunc);
        assert!(unavail, "missing resolved path for one marked item");

        let rel = vec![PathBuf::from("relative.txt")];
        let (_, _, unavail) = selection_snapshot(&rel, 1, 10);
        assert!(unavail, "non-absolute path counts as unavailable");
    }
}
