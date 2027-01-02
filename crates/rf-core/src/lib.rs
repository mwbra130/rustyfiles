//! rf-core: platform-independent model for rustyfiles (entries, sorting, filtering, navigation).

pub mod cliphist;
pub mod ical;
pub mod addrcmd;
pub mod elf;
pub mod entry;
pub mod filediff;
pub mod format;
pub mod history;
pub mod hotkey;
pub mod media_duration;
pub mod tr;
pub mod namefilter;
pub mod emoji;
pub mod navtree;
pub mod openrules;
pub mod organize;
pub mod panecompare;
pub mod treecompare;
pub mod previewpane;
pub mod freedesktop_trash;
pub mod recycle_bin;
pub mod hyperdrive;
pub mod launchguard;
pub mod loose;
pub mod propcols;
pub mod rename;
pub mod shelf;
pub mod sort;
pub mod sortkeys;
pub mod syncstate;
pub mod dcjpeg;
pub mod thumbcache;
pub mod tags;
pub mod touched;
pub mod transfer;
pub mod treemap;

pub use entry::{Entry, EntryKind, attrs};
pub use history::{History, Location};
pub use sort::{SortDir, SortKey, SortSpec, SortThen};

/// Renames an unreadable settings/data file to `<name>.bozuk-<unix ms>` so a later save
/// cannot silently destroy what the user had (they can fix and restore it). Best effort.
pub fn backup_corrupt(path: &std::path::Path) {
    let _ = std::fs::rename(path, corrupt_backup_path(path));
}

/// A settings save keeps the same name for the backup when it copies the file before replacing it.
pub fn corrupt_backup_path(path: &std::path::Path) -> std::path::PathBuf {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".bozuk-{ms}"));
    path.with_file_name(name)
}

/// Writes `bytes` to `path` and waits until they are on the disk: for the temporary file that is then renamed over a file the user
/// must not lose. WHY: the rename can reach the disk before the data does. When Windows stopped with a blue screen in between, the
/// settings file had its new name and its length but only zeros in it, and every setting was back at its default (issue 8850).
pub fn write_flushed(path: &std::path::Path, bytes: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes.as_ref())?;
    f.sync_all()
}

/// Reads a small config file, retrying briefly on transient errors (antivirus / sync tools
/// holding it open) so a passing lock is not mistaken for a broken file.
pub fn read_config(path: &std::path::Path) -> std::io::Result<String> {
    // A small config file is at most a few megabytes. A file far past that is damaged or
    // was replaced by something else. Reading gigabytes of it at startup helps nobody.
    // Past the limit it gives the same error as a damaged file, so callers keep it aside.
    read_config_with_limit(path, Some(64 * 1024 * 1024))
}

/// Reads the tag file. It grows with every file the user tags, so it has no size limit.
/// A large tag file opens as it does today.
pub(crate) fn read_tag_file(path: &std::path::Path) -> std::io::Result<String> {
    read_config_with_limit(path, None)
}

fn read_config_with_limit(path: &std::path::Path, limit: Option<u64>) -> std::io::Result<String> {
    let read_once = |path: &std::path::Path| -> std::io::Result<String> {
        use std::io::Read as _;
        let mut file = std::fs::File::open(path)?;
        let room = file.metadata().map(|m| limit.map_or(m.len(), |limit| m.len().min(limit + 1))).unwrap_or(0);
        let mut text = String::with_capacity(room as usize);
        match limit {
            Some(limit) => {
                file.by_ref().take(limit + 1).read_to_string(&mut text)?;
            }
            None => {
                file.read_to_string(&mut text)?;
            }
        }
        if limit.is_some_and(|limit| text.len() as u64 > limit) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "config file is far too large"));
        }
        Ok(text)
    };
    let mut last = None;
    for attempt in 0..3 {
        match read_once(path) {
            Ok(t) => return Ok(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || e.kind() == std::io::ErrorKind::InvalidData => return Err(e),
            Err(e) => {
                last = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("read failed")))
}
pub mod desktop;
pub mod textload;
pub mod legacynames;
pub mod wintags;
#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_config_file_past_the_limit_is_damaged_but_the_tag_file_has_no_limit() {
        let path = std::env::temp_dir().join(format!("rf config limit {}", std::process::id()));
        std::fs::write(&path, "12345").unwrap();
        let past = read_config_with_limit(&path, Some(4)).unwrap_err();
        assert_eq!(past.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(read_config_with_limit(&path, Some(5)).unwrap(), "12345");
        assert_eq!(read_tag_file(&path).unwrap(), "12345");
        std::fs::remove_file(&path).unwrap();
    }
}
