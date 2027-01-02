//! A server's items, FTP or SFTP alike: what the app does to them asks here, and the address says which one does it (issue 1379).

use std::path::{Path, PathBuf};

use crate::{ftp, sftp};

fn is_sftp(url: &str) -> bool {
    sftp::is_sftp(Path::new(url))
}

/// Deletes `url`: a file, or a folder with all it holds.
pub fn delete(url: &str, is_dir: bool) -> std::io::Result<()> {
    if is_sftp(url) { sftp::delete(url, is_dir) } else { ftp::delete(url, is_dir) }
}

/// [`delete`] for an item a cut has moved away: only what was downloaded (`Fetched::seen`) goes. Returns what stayed, by server path.
pub fn delete_seen(url: &str, is_dir: bool, seen: &sftp::Seen) -> std::io::Result<Vec<String>> {
    if is_sftp(url) { sftp::delete_seen(url, is_dir, seen) } else { ftp::delete_seen(url, is_dir, seen) }
}

/// Renames `url` to `new_name` in the same folder.
pub fn rename(url: &str, new_name: &str) -> std::io::Result<()> {
    if is_sftp(url) { sftp::rename(url, new_name) } else { ftp::rename(url, new_name) }
}

/// The items of the folder `url`.
pub fn list(url: &str) -> std::io::Result<Vec<rf_core::Entry>> {
    if is_sftp(url) { sftp::list(url) } else { ftp::list(url) }
}

/// Makes the folder `name` inside `dir_url`.
pub fn make_dir(dir_url: &str, name: &str) -> std::io::Result<()> {
    if is_sftp(dir_url) { sftp::make_dir(dir_url, name) } else { ftp::make_dir(dir_url, name) }
}

/// Makes an empty file `name` in `dir_url`. `AlreadyExists` lets New try the next number.
pub fn new_file(dir_url: &str, name: &str) -> std::io::Result<()> {
    if is_sftp(dir_url) {
        return sftp::new_file(dir_url, name);
    }
    // (it is made on this computer first: a name that is a path would be written, and deleted, somewhere else)
    if rf_core::rename::validate(name).is_err() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    // FTP has no exclusive create like SFTP's (#1716). The name may have been taken since the
    // window listed this folder. Check again before sending an empty file over it.
    check_new_name(dir_url, name, &ftp::list(dir_url)?)?;
    let tmp = std::env::temp_dir().join(format!("rustyfiles-new-{}", std::process::id()));
    std::fs::create_dir_all(&tmp)?;
    let file = tmp.join(name);
    std::fs::write(&file, b"")?;
    let r = ftp::upload(&file, dir_url);
    let _ = std::fs::remove_file(&file);
    r
}

fn check_new_name(dir_url: &str, name: &str, there: &[rf_core::Entry]) -> std::io::Result<()> {
    if there.iter().any(|e| same_name(dir_url, name, &e.name)) {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    Ok(())
}

/// Downloads the file `url` to `dest`, over an earlier copy only once it is all here.
pub fn download(url: &str, dest: &Path) -> std::io::Result<()> {
    whole_or_not(dest, |to| if is_sftp(url) { sftp::download(url, to) } else { ftp::download(url, to) })
}

/// Downloads to a folder of its own beside `dest` and puts the file in place when it is whole.
///
/// WHY (found by Leonardottavi, PR 5327): a file opened from a server is downloaded over the copy of the last time, which may hold
/// changes saved there since. A connection that broke off left half a file in its place, or none.
fn whole_or_not(dest: &Path, write: impl FnOnce(&Path) -> std::io::Result<()>) -> std::io::Result<()> {
    // "notes.txt.rfpart" can be another file opened from this server folder (#1716).
    // Claim a fresh folder so even two opens of the same file have separate downloads.
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = loop {
        let dir = dest.with_file_name(format!(".rf-download-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        if dir.as_os_str().eq_ignore_ascii_case(dest.as_os_str()) {
            continue;
        }
        match std::fs::create_dir(&dir) {
            Ok(()) => break dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let part = dir.join("part");
    let result = write(&part).and_then(|()| std::fs::rename(&part, dest));
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    let _ = std::fs::remove_dir(dir);
    result
}

/// Downloads `url` into `dest_dir` under its own name: a file, or a folder with all it holds. Returns what was made.
pub fn download_into(url: &str, is_dir: bool, dest_dir: &Path) -> std::io::Result<PathBuf> {
    if is_sftp(url) { sftp::download_into(url, is_dir, dest_dir) } else { ftp::download_into(url, is_dir, dest_dir) }
}

/// [`download_into`], saying which server paths inside the item did not come down. Only SFTP stops when `stop` says so
/// (`Interrupted`); an FTP download runs to its end.
pub fn download_checked(url: &str, is_dir: bool, dest_dir: &Path, stop: &dyn Fn() -> bool) -> std::io::Result<sftp::Fetched> {
    if is_sftp(url) {
        sftp::download_checked(url, is_dir, dest_dir, stop)
    } else {
        ftp::download_checked(url, is_dir, dest_dir)
    }
}

/// Uploads a local file into the remote folder `dir_url`.
pub fn upload(local: &Path, dir_url: &str) -> std::io::Result<()> {
    if is_sftp(dir_url) { sftp::upload(local, dir_url) } else { ftp::upload(local, dir_url) }
}

/// Uploads a local file or folder, with all it holds, into the remote folder `dir_url`.
pub fn upload_tree(local: &Path, dir_url: &str) -> std::io::Result<()> {
    if is_sftp(dir_url) { sftp::upload_tree(local, dir_url) } else { ftp::upload_tree(local, dir_url) }
}

/// [`upload_tree`] under the name `name`, a plain name in `dir_url`: a copy kept beside an item of the same name there.
pub fn upload_tree_as(local: &Path, dir_url: &str, name: &str) -> std::io::Result<()> {
    if is_sftp(dir_url) { sftp::upload_tree_as(local, dir_url, name) } else { ftp::upload_tree_as(local, dir_url, name) }
}

/// How an upload reserves a name in a server folder: on SFTP as written (a Unix server tells `a.txt` from
/// `A.txt`), on FTP whatever their case (Windows' and phones' FTP servers do not).
pub fn name_key(dir_url: &str, name: &str) -> String {
    if is_sftp(dir_url) { name.to_owned() } else { name.to_lowercase() }
}

pub fn same_name(dir_url: &str, a: &str, b: &str) -> bool {
    name_key(dir_url, a) == name_key(dir_url, b)
}

/// The name a copy kept beside `name` gets in a folder where `taken` says which names are used: "name (2).ext", "name (3).ext"…,
/// as a copy on this PC names it. A folder's name keeps its dot.
pub fn kept_name(name: &str, is_dir: bool, taken: &dyn Fn(&str) -> bool) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !taken(c)).expect("a free name")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file opened from a server lies where the copy of the last time is.
    #[test]
    fn a_download_that_breaks_off_leaves_the_earlier_copy() {
        let dir = std::env::temp_dir().join(format!("rf-remote-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("notes.txt");
        std::fs::write(&file, b"changed here").unwrap();
        let broke = whole_or_not(&file, |to| {
            std::fs::write(to, b"hal")?;
            Err(std::io::ErrorKind::ConnectionReset.into())
        });
        assert_eq!(broke.unwrap_err().kind(), std::io::ErrorKind::ConnectionReset);
        assert_eq!(std::fs::read(&file).unwrap(), b"changed here");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
        whole_or_not(&file, |to| std::fs::write(to, b"from the server")).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"from the server");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn opening_a_server_file_leaves_another_file_named_with_rfpart_alone() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!("rf-remote-beside-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("notes.txt");
        let other = dir.join("notes.txt.rfpart");
        fs::write(&other, b"edited here").unwrap();
        let failed = whole_or_not(&file, |_| Err(std::io::ErrorKind::ConnectionRefused.into()));
        assert_eq!(failed.unwrap_err().kind(), std::io::ErrorKind::ConnectionRefused);
        assert_eq!(fs::read(&other).unwrap(), b"edited here");
        whole_or_not(&file, |first| {
            fs::write(first, b"first")?;
            whole_or_not(&file, |second| fs::write(second, b"second"))?;
            assert_eq!(fs::read(&file)?, b"second");
            assert_eq!(fs::read(first)?, b"first");
            Ok(())
        }).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"first");
        assert_eq!(fs::read(&other).unwrap(), b"edited here");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_kept_copy_is_numbered_before_its_extension() {
        let none = |_: &str| false;
        assert_eq!(kept_name("a.txt", false, &none), "a (2).txt");
        assert_eq!(kept_name("archive.tar.gz", false, &none), "archive.tar (2).gz");
        assert_eq!(kept_name("v1.2", true, &none), "v1.2 (2)", "a folder keeps its dot");
        assert_eq!(kept_name(".bashrc", false, &none), ".bashrc (2)");
        let taken = |n: &str| n == "a (2).txt" || n == "a (3).txt";
        assert_eq!(kept_name("a.txt", false, &taken), "a (4).txt");
    }

    #[test]
    fn a_new_text_document_on_ftp_passes_over_names_taken_since_the_last_refresh() {
        use rf_core::{Entry, EntryKind};
        let url = "ftp://h/folder";
        let there = [
            Entry::new("New text document.txt", EntryKind::File, 33, 0, 0, 0),
            Entry::new("New text document (2).TXT", EntryKind::Dir, 0, 0, 0, 0),
        ];
        for name in ["New text document.txt", "New text document (2).txt"] {
            assert_eq!(check_new_name(url, name, &there).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        }
        check_new_name(url, "New text document (3).txt", &there).unwrap();
    }

    #[test]
    fn sftp_names_differ_by_case_and_ftp_names_do_not() {
        assert!(!same_name("sftp://me@h/d", "a.txt", "A.txt"));
        assert!(same_name("sftp://me@h/d", "a.txt", "a.txt"));
        assert!(same_name("ftp://h/d", "a.txt", "A.TXT"));
    }
}
