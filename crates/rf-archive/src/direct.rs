//! Extracted files are written past the Windows file cache.
//!
//! Written through the cache, an extraction is reported done while Windows still has gigabytes
//! of it to write back, and an archive bigger than the free memory fills the cache: from then on
//! the extraction runs at the speed of that write-back, and the cache has thrown out what the
//! other programs had in it. Written past the cache (FILE_FLAG_NO_BUFFERING), the bytes go to
//! the disk as they are decoded. Measured figures are in the pull request.
//!
//! Small files too: an archive of many small files otherwise leaves the most write-back of all
//! (Windows writes small files back slowly, one after another). The smallest are the exception, see [`IN_RECORD`]. Only on a local fixed drive;
//! network and removable drives, and every other platform, are written as before.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// Bytes collected before one write to the disk (a smaller file gets a buffer of its own size).
const CHUNK: usize = 4 << 20;
/// Writes past the cache must start on a sector and cover whole sectors; 4 KB is a whole number
/// of 512-byte and 4 KB sectors (a disk with bigger sectors is written through the cache).
const SECTOR: usize = 4096;
/// A file smaller than this fits into its NTFS file record, so written through the cache it leaves no block of its own to write
/// back. Past the cache it took a whole sector, and the cut to its length after it. Measured 2026-12-26: 10,000 files under 600 bytes 4.1 s
/// past the cache, 3.8 s through it, the disk quiet within 3 s either way. Files of 1 to 4 KB gained as much, but
/// the disk was then busy for 20 s more, so they stay past the cache.
const IN_RECORD: u64 = 700;

/// An extracted file being written: through the cache or past it.
// (other platforms only ever make `Cached`)
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Out {
    Cached(BufWriter<File>),
    Direct(Direct),
}

impl Out {
    /// Creates `path` (never over an existing file: an existing name fails with `AlreadyExists`)
    /// for a member of `size` bytes (`u64::MAX` when unknown); past the cache when `direct` allows it.
    pub(crate) fn create_new(path: &Path, size: u64, direct: bool, buffer: usize) -> io::Result<Out> {
        #[cfg(windows)]
        if direct && size >= IN_RECORD {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
            let file = OpenOptions::new().write(true).create_new(true).custom_flags(FILE_FLAG_NO_BUFFERING).open(path)?;
            if sector_size(&file, path).is_some_and(|s| s <= SECTOR as u32) {
                return Ok(Out::Direct(Direct::new(file, size)));
            }
            // sectors over 4 KB, or unknown: the file we just made, opened again through the cache
            let cached = OpenOptions::new().write(true).open(path)?;
            return Ok(Out::Cached(BufWriter::with_capacity(buffer, cached)));
        }
        let _ = direct;
        let buffer = if size < IN_RECORD { SECTOR } else { buffer };
        Ok(Out::Cached(BufWriter::with_capacity(buffer, OpenOptions::new().write(true).create_new(true).open(path)?)))
    }

    /// Whether `create_new` failed because of what holds the name: Windows answers "access denied" where that is a folder.
    pub(crate) fn may_be_taken(e: &io::Error) -> bool {
        matches!(e.kind(), io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied)
    }

    /// The file itself (to mark it before the first byte is written).
    pub(crate) fn file(&self) -> &File {
        match self {
            Out::Cached(w) => w.get_ref(),
            Out::Direct(d) => &d.file,
        }
    }

    /// Writes out what is left and gives the file back (to set its time and close it).
    pub(crate) fn finish(self) -> io::Result<File> {
        match self {
            Out::Cached(w) => w.into_inner().map_err(|e| e.into_error()),
            Out::Direct(d) => d.finish(),
        }
    }
}

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Out::Cached(w) => w.write(b),
            Out::Direct(d) => d.write(b),
        }
    }

    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        match self {
            Out::Cached(w) => w.write_all(b),
            Out::Direct(d) => d.write_all(b),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Out::Cached(w) => w.flush(),
            // only whole sectors can be written: the rest goes out in `finish`
            Out::Direct(_) => Ok(()),
        }
    }
}

/// A file opened with FILE_FLAG_NO_BUFFERING: bytes are collected in a sector-aligned buffer and
/// written a chunk at a time; the last chunk is padded to whole sectors and the file then cut to
/// its real length.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Direct {
    file: File,
    buf: Vec<u8>,
    /// Where in `buf` the aligned chunk starts.
    at: usize,
    /// Bytes written at a time: whole sectors, at most [`CHUNK`].
    cap: usize,
    len: usize,
    total: u64,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl Direct {
    fn new(file: File, size: u64) -> Direct {
        // a small file needs no 4 MB buffer (a member bigger than it said still comes out whole:
        // it is written a buffer at a time)
        let cap = usize::try_from(size).unwrap_or(CHUNK).clamp(1, CHUNK).next_multiple_of(SECTOR);
        let buf = vec![0u8; cap + SECTOR];
        let at = buf.as_ptr().align_offset(SECTOR);
        Direct { file, buf, at, cap, len: 0, total: 0 }
    }

    fn finish(mut self) -> io::Result<File> {
        if self.len > 0 {
            let padded = self.len.next_multiple_of(SECTOR);
            let (at, len) = (self.at, self.len);
            self.buf[at + len..at + padded].fill(0);
            self.file.write_all(&self.buf[at..at + padded])?;
        }
        // the padding of the last sector goes again
        self.file.set_len(self.total)?;
        Ok(self.file)
    }
}

impl Write for Direct {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = b.len().min(self.cap - self.len);
        let at = self.at + self.len;
        self.buf[at..at + n].copy_from_slice(&b[..n]);
        self.len += n;
        self.total += n as u64;
        if self.len == self.cap {
            self.file.write_all(&self.buf[self.at..self.at + self.cap])?;
            self.len = 0;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The sector size writes past the cache have to respect, when Windows tells it. The answer is kept by the root of the path, so
/// extracting many files to one volume asks once. A path with no root asks every time, as before.
#[cfg(windows)]
fn sector_size(f: &File, path: &Path) -> Option<u32> {
    use std::collections::HashMap;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_STORAGE_INFO, FileStorageInfo, GetFileInformationByHandleEx};
    static KEPT: Mutex<Option<HashMap<std::ffi::OsString, u32>>> = Mutex::new(None);
    let root = path.components().next().and_then(|c| match c {
        std::path::Component::Prefix(p) => Some(p.as_os_str().to_os_string()),
        _ => None,
    });
    if let Some(root) = &root
        && let Some(size) = KEPT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(root)).copied()
    {
        return Some(size);
    }
    let mut info = FILE_STORAGE_INFO::default();
    // SAFETY: a correctly sized buffer for the information class asked for
    unsafe {
        GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileStorageInfo, (&raw mut info).cast(), std::mem::size_of::<FILE_STORAGE_INFO>() as u32).ok()?;
    }
    let size = info.LogicalBytesPerSector.max(info.PhysicalBytesPerSectorForPerformance);
    if let Some(root) = root {
        KEPT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(root, size);
    }
    Some(size)
}

/// Whether files extracted into `dir` are written past the cache: on a local fixed drive that is
/// an SSD. Network shares and removable drives keep the cache (their own write caching differs),
/// and so does every disk with a seek penalty, or one that does not say: on a spinning disk the
/// cache is what orders and batches the writes of thousands of small files, and past it each one
/// is a write of its own. `GetDriveTypeW` also calls most USB hard disks and virtual disks "fixed",
/// so the disk itself is asked.
#[cfg(windows)]
pub(crate) fn wanted(dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;
    const DRIVE_FIXED: u32 = 3;
    let Ok(full) = std::path::absolute(dir) else { return false };
    let Some(Component::Prefix(p)) = full.components().next() else { return false };
    let root: Vec<u16> = p.as_os_str().encode_wide().chain("\\".encode_utf16()).chain([0]).collect();
    // SAFETY: a NUL-terminated wide string
    if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
        return false;
    }
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = p.kind() else { return false };
    seek_penalty(letter) == Some(false)
}

/// Whether `path` is on a disk that says it has a seek penalty (a hard disk). A network share, or a disk that does not say, is `false`.
#[cfg(windows)]
pub(crate) fn spinning(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Ok(full) = std::path::absolute(path) else { return false };
    let Some(Component::Prefix(p)) = full.components().next() else { return false };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = p.kind() else { return false };
    seek_penalty(letter) == Some(true)
}

#[cfg(not(windows))]
pub(crate) fn spinning(_path: &Path) -> bool {
    false
}

/// Whether the disk under drive `letter` reports a seek penalty (a spinning disk); `None` when it
/// does not say. A property query needs no access rights.
#[cfg(windows)]
fn seek_penalty(letter: u8) -> Option<bool> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    use windows::core::PCWSTR;
    let dev: Vec<u16> = format!(r"\\.\{}:", letter as char).encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated wide string, buffers of the sizes passed, the handle closed once
    unsafe {
        let h = CreateFileW(PCWSTR(dev.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let q = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        let mut d = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
        let mut got = 0u32;
        let ok = DeviceIoControl(
            h,
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const q).cast()),
            std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((&raw mut d).cast()),
            std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut got),
            None,
        );
        let _ = CloseHandle(h);
        ok.ok()?;
        (got as usize >= std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>()).then_some(d.IncursSeekPenalty)
    }
}

#[cfg(not(windows))]
pub(crate) fn wanted(_dir: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("rf-direct-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A network share is never written past the cache (nor is anything that is not a drive letter).
    #[cfg(windows)]
    #[test]
    fn a_share_keeps_the_cache() {
        assert!(!wanted(Path::new(r"\\localhost\c$\rf-direct-test")));
        assert!(!spinning(Path::new(r"\\localhost\c$\rf-direct-test")));
    }

    /// Sizes around the chunk and sector edges come out byte for byte, past the cache or not,
    /// whether the archive stated the size right, too small or not at all.
    #[test]
    fn every_size_comes_out_whole() {
        let d = tmp("sizes");
        let data: Vec<u8> = (0..CHUNK * 2 + 3 * SECTOR + 17).map(|i| (i * 7 + i / 4093) as u8).collect();
        for (k, len) in [0, 1, SECTOR - 1, SECTOR, SECTOR + 1, CHUNK - 1, CHUNK, CHUNK + 1, data.len()].into_iter().enumerate() {
            for (s, said) in [len as u64, 1, u64::MAX].into_iter().enumerate() {
                for direct in [false, true] {
                    let p = d.join(format!("f{k}-{s}-{direct}"));
                    let mut o = Out::create_new(&p, said, direct, 64 << 10).unwrap();
                    // in odd pieces, as decoders hand them out
                    for piece in data[..len].chunks(65_537) {
                        o.write_all(piece).unwrap();
                    }
                    drop(o.finish().unwrap());
                    assert_eq!(std::fs::read(&p).unwrap(), data[..len], "{len} bytes, said {said}, direct {direct}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The smallest files go through the cache, and one that only said it was small still comes out whole.
    #[cfg(windows)]
    #[test]
    fn a_file_that_fits_its_record_goes_through_the_cache() {
        let d = tmp("record");
        let at = |name: &str, said: u64| Out::create_new(&d.join(name), said, true, 1 << 20).unwrap();
        assert!(matches!(at("0", 0), Out::Cached(_)));
        assert!(matches!(at("699", IN_RECORD - 1), Out::Cached(_)));
        assert!(matches!(at("unknown", u64::MAX), Out::Direct(_)));
        assert!(matches!(at("700", IN_RECORD), Out::Direct(_)));
        let mut o = at("liar", 5);
        o.write_all(&vec![7u8; 100_000]).unwrap();
        drop(o.finish().unwrap());
        assert_eq!(std::fs::read(d.join("liar")).unwrap(), vec![7u8; 100_000]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_existing_name_is_not_written_over() {
        let d = tmp("exists");
        let p = d.join("a.bin");
        std::fs::write(&p, b"old").unwrap();
        for direct in [false, true] {
            assert_eq!(Out::create_new(&p, 3, direct, 1024).err().map(|e| e.kind()), Some(io::ErrorKind::AlreadyExists));
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&d);
    }
}
