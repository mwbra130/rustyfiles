//! Directory junctions: a folder name that leads to another folder on this PC. No administrator rights are needed for one, unlike a
//! symbolic link. Blocking, a few small calls.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::FSCTL_SET_REPARSE_POINT;
use windows::core::PCWSTR;

const TAG_MOUNT_POINT: u32 = 0xA000_0003;

/// Makes `link` a junction to the folder `target` (a full path with a drive letter). One that is there already is turned to the new
/// target in place, so the name never goes missing in between. A folder with something in it is refused by Windows and stays as it is.
pub fn point(link: &Path, target: &Path) -> anyhow::Result<()> {
    set_target(link, target, true)
}

/// A copy must leave an existing folder or junction alone, even if it appeared after the plan was made.
pub(crate) fn point_new(link: &Path, target: &Path) -> anyhow::Result<()> {
    set_target(link, target, false)
}

fn set_target(link: &Path, target: &Path, replace: bool) -> anyhow::Result<()> {
    let data = reparse_data(target)?;
    let made = match std::fs::create_dir(link) {
        Ok(()) => true,
        Err(e) if replace && e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(e) => return Err(e.into()),
    };
    let set = write(link, &data);
    if set.is_err() && made {
        // (an empty folder of that name would be worse than none)
        let _ = std::fs::remove_dir(link);
    }
    set
}

/// The folder a junction leads to, when `link` is one that [`point`] can make again: a symbolic link and a drive mounted in a folder
/// are none.
pub fn target(link: &Path) -> Option<std::path::PathBuf> {
    use std::os::windows::fs::FileTypeExt;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    let kind = std::fs::symlink_metadata(link).ok()?.file_type();
    if !kind.is_symlink_dir() {
        return None;
    }
    // (std calls both kinds a link; the listing tells the tag)
    let name: Vec<u16> = link.as_os_str().encode_wide().chain([0]).collect();
    let mut found = WIN32_FIND_DATAW::default();
    unsafe {
        let h = FindFirstFileW(PCWSTR(name.as_ptr()), &mut found).ok()?;
        let _ = FindClose(h);
    }
    let to = std::fs::read_link(link).ok()?;
    (found.dwReserved0 == TAG_MOUNT_POINT && reparse_data(&to).is_ok()).then_some(to)
}

fn write(link: &Path, data: &[u8]) -> anyhow::Result<()> {
    let name = crate::wide::wide(link);
    unsafe {
        let h = CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            // (the link itself, not the folder it leads to)
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )?;
        let r = DeviceIoControl(h, FSCTL_SET_REPARSE_POINT, Some(data.as_ptr() as *const _), data.len() as u32, None, 0, None, None);
        let _ = CloseHandle(h);
        r?;
    }
    Ok(())
}

/// The bytes Windows keeps for a junction to `target` (`REPARSE_DATA_BUFFER`, its mount point form). Pure.
fn reparse_data(target: &Path) -> anyhow::Result<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    let shown: Vec<u16> = target.as_os_str().encode_wide().collect();
    let drive = shown.first().is_some_and(|c| u8::try_from(*c).is_ok_and(|c| c.is_ascii_alphabetic()));
    if !drive || shown.get(1) != Some(&(b':' as u16)) || shown.get(2) != Some(&(b'\\' as u16)) || shown.contains(&0) {
        anyhow::bail!("a junction needs a full path with a drive letter: {}", target.display());
    }
    let mut kept: Vec<u16> = r"\??\".encode_utf16().collect();
    kept.extend_from_slice(&shown);
    let bytes = |n: usize| u16::try_from(n * 2).map_err(|_| anyhow::anyhow!("the path is too long for a junction"));
    let (kept_len, shown_len) = (bytes(kept.len())?, bytes(shown.len())?);
    let shown_at = bytes(kept.len() + 1)?;
    // four lengths and both names, each with its ending zero
    let data_len = bytes(4 + kept.len() + 1 + shown.len() + 1)?;
    let mut out = Vec::with_capacity(8 + data_len as usize);
    out.extend_from_slice(&TAG_MOUNT_POINT.to_le_bytes());
    for v in [data_len, 0, 0, kept_len, shown_at, shown_len] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for c in kept.iter().chain([&0]).chain(shown.iter()).chain([&0]) {
        out.extend_from_slice(&c.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::point;
    use std::path::Path;

    #[test]
    fn a_junction_leads_to_its_folder_and_is_turned_to_another_in_place() {
        let dir = std::env::temp_dir().join(format!("rf-junction-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (one, two) = (dir.join("1.0"), dir.join("2.0 ğ"));
        for (d, t) in [(&one, "one"), (&two, "two")] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("v.txt"), t).unwrap();
        }
        let link = dir.join("current");
        point(&link, &one).unwrap();
        assert_eq!(std::fs::read_to_string(link.join("v.txt")).unwrap(), "one");
        assert_eq!(std::fs::read_link(&link).unwrap(), one, "read back as it was given");
        point(&link, &two).unwrap();
        assert_eq!(std::fs::read_to_string(link.join("v.txt")).unwrap(), "two");
        // removing the link leaves the folder it leads to
        std::fs::remove_dir(&link).unwrap();
        assert!(two.join("v.txt").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_with_files_in_it_is_not_turned_into_a_junction() {
        let dir = std::env::temp_dir().join(format!("rf-junction-full-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::create_dir_all(dir.join("mine")).unwrap();
        std::fs::write(dir.join("mine").join("a.txt"), "a").unwrap();
        assert!(point(&dir.join("mine"), &dir.join("target")).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("mine").join("a.txt")).unwrap(), "a");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_full_path_with_a_drive_letter_is_taken() {
        for bad in ["", "current", r"C:current", r"\\server\share\x", r"\\?\C:\x"] {
            assert!(super::reparse_data(Path::new(bad)).is_err(), "{bad}");
        }
        assert!(super::reparse_data(Path::new(r"C:\x")).is_ok());
    }
}
