//! Linux platform layer for rustyfiles.
//!
//! This crate is compiled as an empty stub on non-Linux targets so that
//! `cargo test --workspace` on Windows and macOS pays zero cost and pulls no
//! Unix-only dependencies.

#![cfg(target_os = "linux")]

mod ops;
pub mod collate;
pub mod convert_documents;
pub mod dbus;
pub mod discovery;
pub mod fileattrs;
pub mod editor_entries;
pub mod terminal_entries;
pub use rf_core::elf;
pub mod desktop_icon;
mod devices;
pub mod rotate_image;
pub mod ffmpeg_audio;
pub mod ffmpeg_video;
mod inotify;
pub mod indexer;
pub mod lockers;
pub mod gvfs;
pub mod kio;
// SFTP (issue 1379), camera embedded thumbnails, and the translator of the shared crates' texts (issue 1225):
// the Windows build's own pure-Rust code, shared directly on Linux.
#[path = "../../rf-win/src/embedded_thumb.rs"]
pub mod embedded_thumb;
#[path = "../../rf-win/src/sftp.rs"]
pub mod sftp;
#[path = "../../rf-win/src/tr.rs"]
pub mod tr;
pub mod mpegts;
pub mod openwith;
pub mod pe;
pub mod platform;
pub mod propcols;
pub mod recent;
pub mod search;
mod stubs;
pub mod thumbnails;

pub use platform::*;
pub use stubs::*;
pub use dbus::filemanager1;

pub use platform::drives::{Drive, DriveKind, list_drives};
pub use platform::known::{KnownFolder, known_folders};
pub use platform::listing::{ListError, list_dir, stat_entry};

/// Whether `program` is in a folder of $PATH (the desktop's helpers, such as notify-send, are optional).
pub(crate) fn on_path(program: &str) -> bool {
    // Asked again and again for the same helpers (ffmpeg, zenity, ...), each time
    // statting every folder in PATH. Remember the answer for this PATH; a changed
    // PATH is a different question and is asked afresh.
    use std::collections::HashMap;
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(std::ffi::OsString, HashMap<String, bool>)>> = Mutex::new(None);
    let Some(path) = std::env::var_os("PATH") else { return false };
    if let Ok(mut seen) = SEEN.lock() {
        let (seen_path, answers) = seen.get_or_insert_with(|| (path.clone(), HashMap::new()));
        if *seen_path != path {
            *seen_path = path.clone();
            answers.clear();
        }
        if let Some(&answer) = answers.get(program) {
            return answer;
        }
        let answer = std::env::split_paths(&path).any(|d| d.join(program).is_file());
        // (only a helper that is there is remembered: one installed while rustyfiles runs is found the next time it is asked for)
        if answer {
            answers.insert(program.to_string(), true);
        }
        return answer;
    }
    std::env::split_paths(&path).any(|d| d.join(program).is_file())
}

pub fn has_subfolder(dir: &std::path::Path) -> Option<bool> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir() || (t.is_symlink() && entry.path().is_dir())) {
            return Some(true);
        }
    }
    Some(false)
}

pub fn explorer_age_ms() -> Option<u64> {
    None
}

/// Milliseconds since process start (used by `RUSTYFILES_TRACE_START`).
pub fn process_age_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lockers_reject_invalid_and_protected_pids() {
        let forbidden = [
            0u32,
            1,
            std::process::id(),
            (i32::MAX as u32).saturating_add(1),
            u32::MAX,
        ];
        for pid in forbidden {
            let locker = lockers::Locker { pid, name: "test".into() };
            assert!(!lockers::can_close(&locker), "can_close should reject pid {pid}");
            assert_eq!(lockers::ask_to_close(pid), 0, "ask_to_close should reject pid {pid}");
            assert!(lockers::end(pid).is_err(), "end should reject pid {pid}");
            assert!(!lockers::running(pid), "running should reject pid {pid}");
        }
    }

    #[test]
    fn rename_no_replace_is_atomic_and_preserves_existing() {
        let base = std::env::temp_dir().join(format!("rf-linux-rename-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let src = base.join("src.txt");
        let dst = base.join("dst.txt");
        let fresh = base.join("fresh.txt");
        let broken_link = base.join("broken_link");

        std::fs::write(&src, b"source").unwrap();
        std::fs::write(&dst, b"existing").unwrap();

        // Must fail with AlreadyExists and keep both files untouched.
        let err = fileops::rename_no_replace(&src, &dst).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&src).unwrap(), b"source");
        assert_eq!(std::fs::read(&dst).unwrap(), b"existing");

        // Must also fail on a dangling symlink (unlike Path::exists()).
        std::os::unix::fs::symlink(base.join("nonexistent-target"), &broken_link).unwrap();
        let err = fileops::rename_no_replace(&src, &broken_link).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(src.exists());

        // Must succeed when destination does not exist.
        fileops::rename_no_replace(&src, &fresh).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&fresh).unwrap(), b"source");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn default_fm_off_removes_only_our_name() {
        let ours = "[Default Applications]\ninode/directory=com.rustyfiles.linux.desktop\ntext/plain=nvim.desktop\n";
        assert_eq!(default_fm::without_us(ours), "[Default Applications]\ntext/plain=nvim.desktop\n");
        let shared = "[Default Applications]\ninode/directory=com.rustyfiles.linux.desktop;thunar.desktop;\n";
        assert_eq!(default_fm::without_us(shared), "[Default Applications]\ninode/directory=thunar.desktop;\n");
        let other = "[Default Applications]\ninode/directory=thunar.desktop\n";
        assert_eq!(default_fm::without_us(other), other);
        let entry = default_fm::entry_text("/usr/bin/rustyfiles");
        assert!(entry.contains("MimeType=inode/directory;") && entry.contains("\nExec=/usr/bin/rustyfiles %U\n"));
        assert!(!entry.contains("StartupWMClass"), "the package's entry is the one the window belongs to");
    }

    #[test]
    fn an_older_default_fm_entry_gives_the_window_back_to_the_package_entry() {
        let file = std::env::temp_dir().join(format!("rf-entry-test-{}.desktop", std::process::id()));
        let now = default_fm::entry_text("/opt/rf/rustyfiles");
        std::fs::write(&file, format!("{now}StartupWMClass=com.rustyfiles.linux\n")).unwrap();
        assert!(default_fm::drop_window_class(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), now);
        assert!(!default_fm::drop_window_class(&file), "nothing left to change");
        let _ = std::fs::remove_file(&file);
        assert!(!default_fm::drop_window_class(&file), "no entry of our own");
    }

    #[test]
    fn a_default_fm_entry_has_quotes_only_when_the_path_needs_them() {
        assert!(default_fm::entry_text("/home/josé/rustyfiles-1.3_x.AppImage").contains("\nExec=/home/josé/rustyfiles-1.3_x.AppImage %U\n"));
        let spaced = default_fm::entry_text("/opt/My Apps/rustyfiles");
        assert!(spaced.contains("\nExec=\"/opt/My Apps/rustyfiles\" %U\n"));

        // an entry an older version wrote, with the quotes always there
        let file = std::env::temp_dir().join(format!("rf-entry-quotes-test-{}.desktop", std::process::id()));
        let now = default_fm::entry_text("/opt/rf/rustyfiles");
        std::fs::write(&file, now.replace("/opt/rf/rustyfiles", "\"/opt/rf/rustyfiles\"")).unwrap();
        assert!(default_fm::drop_exec_quotes(&file));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), now);
        assert!(!default_fm::drop_exec_quotes(&file), "nothing left to change");
        std::fs::write(&file, &spaced).unwrap();
        assert!(!default_fm::drop_exec_quotes(&file), "quotes the path needs stay");
        let _ = std::fs::remove_file(&file);
        assert!(!default_fm::drop_exec_quotes(&file), "no entry of our own");
    }

    #[test]
    fn list_dir_and_has_subfolder_classify_directory_symlinks_as_dirs() {
        let base = std::env::temp_dir().join(format!("rf-symlink-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let target_dir = base.join("real_dir");
        let target_file = base.join("real_file.txt");
        let listing_dir = base.join("listing");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&listing_dir).unwrap();
        std::fs::write(&target_file, b"hello").unwrap();
        std::os::unix::fs::symlink(&target_dir, listing_dir.join("dir_link")).unwrap();
        std::os::unix::fs::symlink(&target_file, listing_dir.join("file_link")).unwrap();
        std::os::unix::fs::symlink(base.join("does_not_exist"), listing_dir.join("broken_link")).unwrap();

        let mut entries = Vec::new();
        listing::list_dir(&listing_dir, 64, &|| false, &mut |b| entries.extend(b)).unwrap();

        let dir_link = entries.iter().find(|e| &*e.name == "dir_link").expect("dir_link listed");
        assert!(dir_link.is_dir(), "symlink to directory should be EntryKind::Dir");
        assert!(dir_link.link, "dir_link should retain link flag");

        let file_link = entries.iter().find(|e| &*e.name == "file_link").expect("file_link listed");
        assert!(!file_link.is_dir(), "symlink to file should be EntryKind::File");
        assert!(file_link.link, "file_link should retain link flag");
        assert_eq!(file_link.size, 5);

        let broken_link = entries.iter().find(|e| &*e.name == "broken_link").expect("broken_link listed");
        assert!(!broken_link.is_dir());
        assert!(broken_link.link);

        assert_eq!(has_subfolder(&listing_dir), Some(true));
        assert!(fileinfo::info(&listing_dir.join("dir_link")).unwrap().is_dir);
        let _ = std::fs::remove_dir_all(&base);
    }
}
