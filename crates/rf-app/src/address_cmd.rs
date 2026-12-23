//! Commands typed into the address field (GitHub issue 14; setting `address_commands`, on by default as in Explorer).
//!
//! Explorer lets one focus the address bar, type `cmd` (or `powershell`, `wt`, `"C:\Tools\a b\x.exe" /s`) and press Enter: the
//! program starts with the open folder as its working directory and the window stays where it is. This file does that for the
//! text confirmed with Enter, in this order:
//!
//! 1. the text is a PLACE, read exactly as before (`parse_location`: absolute or relative path, drive, `%VAR%`, `@alias`, `home`;
//!    `shell:` places never get here). A relative name is also tried inside the open folder, first, so a folder or file there with
//!    the typed name always wins over a program of that name. If a place exists the tab goes there.
//! 2. only when no such place exists is the text a COMMAND: the first word (or the quoted first part) is the program, the rest are
//!    its arguments as typed. The program is looked for as the Run box would (`rf_win::runcmd`), and started through the shell with
//!    the open folder as the working directory (the profile folder when the tab shows something that is not a folder on disk). The
//!    tab stays, the field shows its path again. No elevation is asked for.
//!    A full path to a program typed ALONE (no arguments) names a file that exists, so it is a place and the tab goes to that file,
//!    as the brief wants ("a folder or file that has the typed name always wins"); the same path with any argument is a command.
//! 3. neither: the field does what it always did with a path that does not exist (the tab goes there and shows its message).
//!    Nothing is started. A web address typed here is also "neither": it is handled as every other missing path was, nothing new.
//!
//! Looking at the disk, searching for the program and starting it all happen off the UI thread. The look at the disk is given
//! [`LOOK_LIMIT`]: a dead mapped drive or a slow share must not hold the field; when the disk does not answer in time the text is
//! taken as a place (what it always was), never as a program.
//!
//! A program is started ONLY from this file, and this file is entered only from the address field's Enter handler
//! ([`Workspace::enter_address_text`], and not for a completion that was picked from the list): `parse_location`, `expand_env`, the
//! completions and every other way a path reaches the window turn text into a place and cannot start anything. A test below reads
//! the sources to keep it that way.
//!
//! This is a child module of `workspace` (see the `#[path]` line there).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rf_core::addrcmd::{self, Intent};
use rf_win::runcmd::{self, Started};

use super::*;

/// What the background work came to.
enum Outcome {
    /// A place that exists (maybe the typed name inside the open folder): go there.
    Go(PathBuf),
    /// A FILE that exists (typed path): as Explorer does, the tab goes to the folder it is in, selects the file and opens it as a
    /// double-click on its row would (`FolderView::open_file_after_load`). Archives that open as folders here stay `Go`.
    File(PathBuf),
    /// No place and no program: the field does what it did before.
    Neither,
    /// A program was started (or Windows is still starting it, or the user declined its own prompt: nothing to show).
    Started,
    /// A program was found and Windows refused to start it: the message to show.
    Failed(String),
}

impl Workspace {
    /// Linux: connects the network address `uri` through GVfs, off the UI thread, signed in with `password` when there is one,
    /// and opens the folder GVfs shows it at; the sidebar's network places are read again to list it. A place that wants a
    /// login asks for the password, and asks again when the server refused it.
    #[cfg(target_os = "linux")]
    pub(super) fn connect_network_place(&mut self, uri: String, password: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let u = uri.clone();
        let work = cx.background_spawn(async move {
            let limit = Duration::from_secs(30);
            match password {
                Some(pw) => rf_win::gvfs::mount_with_password(&u, &pw, limit),
                None => rf_win::gvfs::mount(&u, limit),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |ws, window, cx| match result {
                Ok(dir) => {
                    ws.places.update(cx, |p, cx| p.refresh(cx));
                    ws.navigate(Location::Path(dir), window, cx);
                }
                Err(e) if rf_win::gvfs::wants_login(&e) => ws.ask_network_password(uri, rf_win::gvfs::login_refused(&e), window, cx),
                Err(e) => crate::prompt::notice(crate::t!("Could not connect to the network place"), format!("{e:#}"), window, cx),
            });
        })
        .detach();
    }

    /// Linux: the password of the network place `uri`, for the user GVfs signs in as (the address's, or the login's);
    /// `refused`: the last one was not accepted. Cancel or Escape leaves the place unconnected.
    #[cfg(target_os = "linux")]
    fn ask_network_password(&mut self, uri: String, refused: bool, window: &mut Window, cx: &mut Context<Self>) {
        use crate::prompt::{Button, Kind};
        let msg = if refused {
            crate::t!("The password was not accepted. Try again.")
        } else {
            crate::t!("This place asks for a password. It is used for this connection only and is not saved. To sign in as another user, put the name in the address: smb://name@server/share")
        };
        let me = cx.entity().downgrade();
        crate::prompt::show_secret(
            format!("{} — {}", crate::t!("Parola"), rf_win::gvfs::login_target(&uri)),
            Some(msg.to_string()),
            crate::t!("Parola").to_string(),
            vec![
                Button::new(crate::t!("Tamam"), Kind::Primary, move |text, window, cx| {
                    let pw = text.unwrap_or_default();
                    if pw.is_empty() {
                        return Err(crate::t!("Parola boş olamaz").to_string());
                    }
                    let uri = uri.clone();
                    let _ = me.update(cx, |ws, cx| ws.connect_network_place(uri, Some(pw), window, cx));
                    Ok(())
                }),
                Button::cancel(),
            ],
            window,
            cx,
        );
    }

    /// Linux: disconnects the network place GVfs shows at `dir`, off the UI thread; the tabs in it go Home.
    #[cfg(target_os = "linux")]
    pub(super) fn disconnect_network_place(&mut self, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let d = dir.clone();
        let work = cx.background_spawn(async move { rf_win::gvfs::unmount(&d, Duration::from_secs(30)) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                ws.places.update(cx, |p, cx| p.refresh(cx));
                match result {
                    Ok(()) => {
                        if matches!(ws.active_tab().read(cx).location(), Location::Path(p) if p.starts_with(&dir)) {
                            ws.navigate(Location::Home, window, cx);
                        }
                    }
                    Err(e) => crate::prompt::notice(crate::t!("Could not disconnect the network place"), format!("{e:#}"), window, cx),
                }
            });
        })
        .detach();
    }

    /// The address field's Enter. `from_completion`: the text is a completion that was picked in the list (arrow keys), which is a
    /// place by construction and never a command.
    ///
    /// Called by the Enter handler of the address field only.
    pub(super) fn enter_address_text(&mut self, text: String, from_completion: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Linux: a network address (smb://server/share, dav://host/) is connected through GVfs first, off the UI thread, and
        // the folder GVfs shows it at is opened (sftp:// is rustyfiles' own, as on Windows)
        #[cfg(target_os = "linux")]
        if rf_win::gvfs::is_uri(&text) {
            self.focus_active(window, cx);
            self.connect_network_place(text.trim().to_string(), None, window, cx);
            cx.notify();
            return;
        }
        // "*jpg": no path can hold it, so it is a search of the open folder (on Home, of every indexed drive), as typed into
        // the search box, instead of "folder not found" (issue 5247)
        if !from_completion && self.picker.is_none() && rf_core::addrcmd::is_name_pattern(&text) {
            self.run_search(text.trim().to_string(), window, cx);
            cx.notify();
            return;
        }
        let Some(loc) = parse_location(&text) else {
            self.focus_active(window, cx);
            cx.notify();
            return;
        };
        // Even a disabled account must never reach relative resolution or the command runner.
        if loc.cloud_address().is_some() {
            #[cfg(windows)]
            if self.picker.is_none() && crate::hyperdrive::enabled() {
                self.navigate(loc, window, cx);
            }
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let typed = match &loc {
            Location::Path(p) => p.clone(),
            _ => PathBuf::new(),
        };
        let tab = self.active_tab().clone();
        let open_dir = match tab.read(cx).location() {
            Location::Path(p) if !rf_core::hyperdrive::is_cloud(p) && !rf_win::ftp::is_remote(p) && rf_win::network::server_root(p).is_none() && crate::archive_view::split(p).is_none() => Some(p.clone()),
            _ => None,
        };
        if self.picker.is_some() {
            if let Location::Path(p) = &loc {
                let candidate = resolve_typed_path(p, open_dir.as_deref());
                if picker_file_check_possible(p, &candidate, &text, from_completion) {
                    let probe = candidate.clone();
                    let work = cx.background_spawn(async move { path_is_file_in_time(&probe, Instant::now()) });
                    self.focus_active(window, cx);
                    cx.spawn_in(window, async move |this, cx| {
                        let is_file = work.await;
                        let _ = this.update_in(cx, |ws, window, cx| ws.finish_picker_address(is_file, candidate, tab, window, cx));
                    })
                    .detach();
                    cx.notify();
                    return;
                }
                let dest = if p.is_relative() && open_dir.is_some() { Location::Path(candidate) } else { loc };
                self.navigate(dest, window, cx);
                self.focus_active(window, cx);
                cx.notify();
                return;
            }
            self.navigate(loc, window, cx);
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        // The look at the disk is also what tells a typed FILE from a folder (Explorer opens the file), so it does not depend on the
        // setting: with `address_commands` off only the starting of programs is dropped (`resolve_and_run`).
        let commands = cx.global::<crate::settings::Settings>().address_commands;
        let browse_archives = cx.global::<crate::settings::Settings>().browse_archives;
        let command_possible = command_possible(
            matches!(loc, Location::Path(_)),
            from_completion,
            self.picker.is_some(),
            true,
            &text,
            typed.is_relative() && open_dir.is_some(),
        );
        if !command_possible {
            // the way it always was: go to the place
            self.navigate(loc, window, cx);
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        let work = cx.background_spawn(async move { resolve_and_run(&text, &typed, open_dir.as_deref(), commands, browse_archives) });
        self.focus_active(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let _ = this.update_in(cx, |ws, window, cx| ws.finish_address_text(outcome, tab, loc, window, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_address_text(&mut self, outcome: Outcome, tab: Entity<FolderView>, typed: Location, window: &mut Window, cx: &mut Context<Self>) {
        let go = |ws: &mut Self, loc: Location, window: &mut Window, cx: &mut Context<Self>| {
            if ws.tabs.get(ws.active).is_some_and(|t| t.view() == &tab) {
                ws.navigate(loc, window, cx);
            } else {
                // the user switched tabs in the meantime: the answer belongs to the tab that asked
                tab.update(cx, |v, cx| v.navigate(loc, cx));
            }
        };
        match outcome {
            Outcome::Go(p) => go(self, Location::Path(p), window, cx),
            Outcome::File(file) => {
                let Some(dir) = file.parent().map(Path::to_path_buf) else { return go(self, Location::Path(file), window, cx) };
                go(self, Location::Path(dir), window, cx);
                tab.update(cx, |v, cx| v.open_file_after_load(file, cx));
            }
            Outcome::Neither => go(self, typed, window, cx),
            Outcome::Started => {}
            Outcome::Failed(why) => {
                use crate::prompt::{Button, Kind};
                crate::prompt::show(t!("Program başlatılamadı"), Some(why), None, vec![Button::new(t!("Tamam"), Kind::Primary, |_, _, _| Ok(()))], window, cx);
            }
        }
        cx.notify();
    }

    fn finish_picker_address(&mut self, is_file: bool, candidate: PathBuf, tab: Entity<FolderView>, window: &mut Window, cx: &mut Context<Self>) {
        if is_file && self.picker.is_some() {
            crate::picker::pick_address_file(self, tab, candidate, window, cx);
            cx.notify();
            return;
        }
        let loc = Location::Path(candidate);
        if self.tabs.get(self.active).is_some_and(|t| t.view() == &tab) {
            self.navigate(loc, window, cx);
        } else {
            tab.update(cx, |v, cx| v.navigate(loc, cx));
        }
        cx.notify();
    }
}

fn has_trailing_sep(raw: &str) -> bool {
    raw.trim().trim_matches('"').ends_with(['\\', '/'])
}

fn picker_file_check_possible(typed: &Path, candidate: &Path, raw_text: &str, from_completion: bool) -> bool {
    !from_completion
        && !has_trailing_sep(raw_text)
        && !rf_win::ftp::is_remote(typed)
        && rf_win::network::server_root(typed).is_none()
        && candidate.is_absolute()
        && candidate.parent().is_some()
}

/// Is this Enter allowed to look at the disk and maybe start a program? Not for a completion that was picked, nor while a picker is
/// open, nor with the setting off, nor for text that is not a path (`home`). Text that can only be a place goes there at once
/// (no disk look), except a relative name while a folder is open: that is read against the open folder, which takes the look.
fn command_possible(is_path: bool, from_completion: bool, picker_open: bool, enabled: bool, text: &str, relative_in_open_dir: bool) -> bool {
    is_path && !from_completion && !picker_open && enabled && (relative_in_open_dir || !addrcmd::is_plain_place(text))
}

/// How long the look at the disk may take in all. Past it the text is taken as a place (see the module doc).
const LOOK_LIMIT: Duration = Duration::from_millis(1500);

/// Runs `f` on a thread of its own and waits for it at most `limit`. `None` when it was not done in time (the thread runs on and
/// its answer is dropped; a file call that hangs on a dead share ends when the network gives up).
fn within<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new().name("rf-addr-look".into()).spawn(move || drop(tx.send(f()))).ok()?;
    rx.recv_timeout(limit).ok()
}

/// [`path_exists`] with the shared time limit of one Enter. A path that cannot be answered in time counts as existing: the tab goes
/// there (as it did before this feature) and shows its own message, and nothing is started on a guess.
fn path_exists_in_time(p: &Path, began: Instant) -> bool {
    let left = LOOK_LIMIT.saturating_sub(began.elapsed()).max(Duration::from_millis(1));
    let p = p.to_path_buf();
    within(left, move || path_exists(&p)).unwrap_or_else(|| {
        log::warn!("address command: the disk did not answer in time; the text is taken as a place");
        true
    })
}

fn path_is_file_in_time(p: &Path, began: Instant) -> bool {
    let left = LOOK_LIMIT.saturating_sub(began.elapsed()).max(Duration::from_millis(1));
    let p = p.to_path_buf();
    within(left, move || std::fs::metadata(&p).is_ok_and(|m| m.is_file())).unwrap_or_else(|| {
        log::warn!("picker address: the disk did not answer in time; treating as folder");
        false
    })
}

/// The readings of the typed path as a place, in the order they are tried, with `.` and `..` folded away. A relative name is read
/// against the open folder ONLY when there is one: the folder of the process (the system folder after an autostart) is not where the
/// user is looking, and a file there must not hide a program (`notepad.exe`).
fn resolve_typed_path(typed: &Path, open_dir: Option<&Path>) -> PathBuf {
    let one = match open_dir.filter(|_| typed.is_relative()) {
        Some(dir) => dir.join(typed),
        None => typed.to_path_buf(),
    };
    addrcmd::normalize_lexical(&one)
}

fn place_readings(typed: &Path, open_dir: Option<&Path>) -> Vec<PathBuf> {
    vec![resolve_typed_path(typed, open_dir)]
}

/// Does `p` exist (a folder or a file)? A path that exists but cannot be read counts: it is a place, and the folder view says why
/// it cannot be opened.
fn path_exists(p: &Path) -> bool {
    match std::fs::metadata(p) {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

/// The folder a started program gets as its working directory: the open folder when it is a folder on the disk, else the profile
/// folder.
fn working_dir(open_dir: Option<&Path>) -> PathBuf {
    open_dir.filter(|d| d.is_dir()).map(Path::to_path_buf).or_else(dirs::home_dir).unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// A typed path that names a file is opened (Explorer), unless it is an archive that opens as a folder here: that one keeps going
/// there, as a double-click on it does (`FolderView::open_entry`).
fn opens_as_file(p: &Path, is_file: bool, browse_archives: bool) -> bool {
    is_file && !(browse_archives && crate::archive_view::is_browsable(p) && !crate::archive_view::runs_as_program(p))
}

/// Place or command or neither, and the starting itself. Runs on a worker thread.
fn resolve_and_run(text: &str, typed: &Path, open_dir: Option<&Path>, commands: bool, browse_archives: bool) -> Outcome {
    let began = Instant::now();
    match addrcmd::decide(text, &place_readings(typed, open_dir), &|p| path_exists_in_time(p, began)) {
        Intent::Place(p) => {
            if opens_as_file(&p, path_is_file_in_time(&p, began), browse_archives) { Outcome::File(p) } else { Outcome::Go(p) }
        }
        Intent::Neither => Outcome::Neither,
        Intent::Command(_) if !commands => Outcome::Neither,
        Intent::Command(readings) => {
            let dir = working_dir(open_dir);
            let Some(found) = runcmd::find(&readings, &dir) else { return Outcome::Neither };
            match runcmd::start(&found, &dir) {
                Started::Yes => {
                    log::info!("address command: started (arguments: {} characters)", found.args.chars().count());
                    Outcome::Started
                }
                Started::Declined => {
                    log::info!("address command: the program's own prompt was declined");
                    Outcome::Started
                }
                Started::Pending => {
                    log::warn!("address command: still starting when the wait ended");
                    Outcome::Started
                }
                Started::Failed(why) => {
                    log::warn!("address command: {why}");
                    Outcome::Failed(why)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    fn sources() -> Vec<(PathBuf, String)> {
        fn walk(dir: &std::path::Path, out: &mut Vec<(PathBuf, String)>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push((p.clone(), std::fs::read_to_string(&p).unwrap()));
                }
            }
        }
        let mut out = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        out
    }

    /// Starting a program from typed text is reachable from one place: the Enter handler of the address field.
    #[test]
    fn only_the_enter_handler_can_reach_the_code_that_starts_programs() {
        let all = sources();
        for (path, text) in &all {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "address_cmd.rs" {
                continue;
            }
            assert!(!text.contains("runcmd::"), "{name} reaches rf_win::runcmd");
            // no module next to workspace.rs (they can all see a `pub(super)` method) may call the Enter handler's entry point
            if name != "workspace.rs" {
                assert!(!text.contains("enter_address_text("), "{name} calls enter_address_text");
            }
        }
        let (_, ws) = all.iter().find(|(p, _)| p.file_name().is_some_and(|n| n == "workspace.rs")).expect("workspace.rs");
        assert_eq!(ws.matches("enter_address_text(").count(), 1, "one caller");
        let at = ws.find("enter_address_text(").unwrap();
        // the source has multi-byte text: move the start of the slice back to a character boundary
        let mut start = at.saturating_sub(2500);
        while !ws.is_char_boundary(start) {
            start -= 1;
        }
        let before = &ws[start..at];
        assert!(before.contains("InputEvent::PressEnter"), "the caller is the address field's Enter handler");
        // the pure place parsers know nothing of programs
        let parse = &ws[ws.find("fn parse_location").unwrap()..ws.find("fn expand_env").unwrap()];
        assert!(!parse.contains("address_cmd") && !parse.contains("runcmd") && !parse.contains("spawn"));
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-addr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn run(text: &str, open_dir: Option<&std::path::Path>, commands: bool) -> super::Outcome {
        let Some(super::Location::Path(typed)) = super::parse_location(text) else { panic!("not a path: {text}") };
        super::resolve_and_run(text, &typed, open_dir, commands, true)
    }

    #[test]
    fn a_typed_file_is_opened_a_typed_folder_is_entered_a_missing_path_is_left_alone() {
        use super::Outcome as O;
        let d = scratch("decide");
        std::fs::write(d.join("note.txt"), b"x").unwrap();
        std::fs::write(d.join("a b.txt"), b"x").unwrap();
        std::fs::write(d.join("pack.zip"), b"PK").unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let s = |p: &str| d.join(p).to_string_lossy().into_owned();
        assert!(matches!(run(&s("note.txt"), None, true), O::File(p) if p == d.join("note.txt")));
        // the setting `address_commands` off does not change that
        assert!(matches!(run(&s("note.txt"), None, false), O::File(_)));
        // quoted, trailing spaces, forward slashes
        assert!(matches!(run(&format!("\"{}\"", s("a b.txt")), None, true), O::File(p) if p == d.join("a b.txt")));
        assert!(matches!(run(&format!("  {}  ", s("note.txt")), None, true), O::File(_)));
        assert!(matches!(run(&s("note.txt").replace('\\', "/"), None, true), O::File(_)));
        // relative to the open folder
        assert!(matches!(run("note.txt", Some(&d), true), O::File(p) if p == d.join("note.txt")));
        assert!(matches!(run("sub\\..\\note.txt", Some(&d), true), O::File(p) if p == d.join("note.txt")));
        // a folder is entered, as before
        assert!(matches!(run(&s("sub"), None, true), O::Go(p) if p == d.join("sub")));
        // an archive that opens as a folder here still does
        assert!(matches!(run(&s("pack.zip"), None, true), O::Go(_)));
        // a path that does not exist keeps its message
        assert!(matches!(run(&s("nope.txt"), None, true), O::Neither));
        // environment variables
        // SAFETY: only this test uses the variable
        unsafe { std::env::set_var("RF_ADDR_TEST_DIR", &d) };
        assert!(matches!(run("%RF_ADDR_TEST_DIR%\\note.txt", None, true), O::File(_)));
        // a web address is never opened or started
        assert!(matches!(run("https://example.com/a.txt", None, true), O::Neither));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_address_field_looks_at_the_disk_only_when_it_may() {
        use super::command_possible as ok;
        // (is_path, from_completion, picker_open, enabled, text, relative_in_open_dir)
        assert!(ok(true, false, false, true, "cmd /k dir", false));
        // the setting is off: the way it always was
        assert!(!ok(true, false, false, false, "cmd /k dir", false));
        // a completion that was picked, or a picker that is open, never starts anything
        assert!(!ok(true, true, false, true, "cmd /k dir", false));
        assert!(!ok(true, false, true, true, "cmd /k dir", false));
        // text that is not a path (home, shell places)
        assert!(!ok(false, false, false, true, "home", false));
        // text that can only be a place goes there without a look...
        assert!(!ok(true, false, false, true, r"\\server\share", false));
        assert!(!ok(true, false, false, true, r"C:\Users\", false));
        // ...but a relative name with a folder open is read against that folder, which takes a look ('docs\' like 'docs')
        assert!(ok(true, false, false, true, r"docs\", true));
        // a command that ends with a separator is a command
        assert!(ok(true, false, false, true, r"cmd /k cd C:\", false));
    }

    #[test]
    fn a_relative_name_is_read_against_the_open_folder_only_and_dots_are_folded() {
        use super::place_readings;
        use std::path::Path;
        let open = Path::new(r"C:\a\b");
        // the folder of the process is not a second reading (a cmd.exe there must not hide the program)
        assert_eq!(place_readings(Path::new("cmd.exe"), Some(open)), vec![PathBuf::from(r"C:\a\b\cmd.exe")]);
        assert_eq!(place_readings(Path::new(".."), Some(open)), vec![PathBuf::from(r"C:\a")]);
        assert_eq!(place_readings(Path::new(r"..\c"), Some(open)), vec![PathBuf::from(r"C:\a\c")]);
        assert_eq!(place_readings(Path::new(r"docs\"), Some(open)), place_readings(Path::new("docs"), Some(open)));
        // no folder open: the text is read as it always was
        assert_eq!(place_readings(Path::new("cmd.exe"), None), vec![PathBuf::from("cmd.exe")]);
        // an absolute path ignores the open folder
        assert_eq!(place_readings(Path::new(r"D:\x\..\y"), Some(open)), vec![PathBuf::from(r"D:\y")]);
    }

    #[test]
    fn a_slow_disk_look_is_cut_short() {
        use std::time::{Duration, Instant};
        assert_eq!(super::within(Duration::from_secs(5), || 7), Some(7));
        let t = Instant::now();
        assert_eq!(super::within(Duration::from_millis(30), || std::thread::sleep(Duration::from_millis(600))), None);
        assert!(t.elapsed() < Duration::from_millis(400));
        // a path that is not there answers "no" at once, with the whole limit still ahead
        let missing = std::env::temp_dir().join(format!("rf-addrcmd-missing-{}", std::process::id()));
        assert!(!super::path_exists_in_time(&missing, Instant::now()));
    }

    #[test]
    fn a_relative_name_is_tried_inside_the_open_folder_first_and_a_program_only_when_no_place_exists() {
        let root = std::env::temp_dir().join(format!("rf-addrcmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cmd")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        // a folder of the same name as the program wins
        assert!(matches!(super::resolve_and_run("cmd", std::path::Path::new("cmd"), Some(&root), true, true), super::Outcome::Go(p) if p == root.join("cmd")));
        assert!(matches!(super::resolve_and_run("docs", std::path::Path::new("docs"), Some(&root), true, true), super::Outcome::Go(p) if p == root.join("docs")));
        // an absolute place that exists
        assert!(matches!(super::resolve_and_run(&root.to_string_lossy(), &root, None, true, true), super::Outcome::Go(p) if p == root));
        // neither a place nor a program: nothing is started
        assert!(matches!(super::resolve_and_run("no-such-thing-rustyfiles", std::path::Path::new("no-such-thing-rustyfiles"), Some(&root), true, true), super::Outcome::Neither));
        assert!(matches!(super::resolve_and_run("https://example.com", std::path::Path::new("https://example.com"), Some(&root), true, true), super::Outcome::Neither));
        assert!(matches!(super::resolve_and_run(r"Z:\no\such\dir", std::path::Path::new(r"Z:\no\such\dir"), None, true, true), super::Outcome::Neither));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_address_only_checks_disk_for_plausible_file_paths() {
        use super::{picker_file_check_possible, resolve_typed_path};
        use std::path::Path;

        let open = Path::new(r"C:\Users\tb\Documents");
        let check = |raw: &str, typed: &str, open_dir: Option<&Path>, from_completion: bool| {
            let t = Path::new(typed);
            let c = resolve_typed_path(t, open_dir);
            picker_file_check_possible(t, &c, raw, from_completion)
        };

        assert!(check(r"C:\a\b.xpi", r"C:\a\b.xpi", None, false));
        assert!(check(r#""C:\a\b.zip""#, r"C:\a\b.zip", None, false));
        assert!(check("C:/a/b.txt", "C:/a/b.txt", None, false));
        assert!(check(r"\\nas\share\file.txt", r"\\nas\share\file.txt", None, false));
        assert!(check("file.xpi", "file.xpi", Some(open), false));

        assert!(!check("file.xpi", "file.xpi", None, false), "relative without open_dir");
        assert!(!check(r"C:\a\b.xpi", r"C:\a\b.xpi", None, true), "picked from completion");
        assert!(!check(r"C:\a\dir\", r"C:\a\dir\", None, false), "trailing backslash");
        assert!(!check("C:/a/dir/", "C:/a/dir/", None, false), "trailing forward slash");
        assert!(!check(r"C:\", r"C:\", None, false), "drive root");
        assert!(!check(r"\\nas", r"\\nas", None, false), "server root");
        assert!(!check(r"\\nas\share", r"\\nas\share", None, false), "share root");
        assert!(!check("ftp://host/file.txt", "ftp://host/file.txt", None, false), "FTP path");
    }

    #[test]
    fn picker_file_check_distinguishes_files_archives_dirs_and_missing_paths() {
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!("rf-picker-addr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let txt = root.join("note.txt");
        let xpi = root.join("ext.xpi");
        let zip = root.join("pack.zip");
        std::fs::write(&txt, b"hi").unwrap();
        std::fs::write(&xpi, b"PK").unwrap();
        std::fs::write(&zip, b"PK").unwrap();

        assert!(super::path_is_file_in_time(&txt, Instant::now()));
        assert!(super::path_is_file_in_time(&xpi, Instant::now()));
        assert!(super::path_is_file_in_time(&zip, Instant::now()));
        assert!(!super::path_is_file_in_time(&root.join("sub"), Instant::now()));
        assert!(!super::path_is_file_in_time(&root.join("missing.txt"), Instant::now()));

        let _ = std::fs::remove_dir_all(&root);
    }
}
