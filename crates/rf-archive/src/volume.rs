//! Split archives (`name.7z.001`, `name.zip.001`, `name.001`, ...): a `Read + Seek` reader that
//! presents the numbered parts as one continuous file, and the writer that makes them.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// `Read + Seek` object safe alias used for archive sources (plain file or volume chain).
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// If `name` (lowercase or not) ends with `.NNN` (3+ digits), returns `(base, number)`.
pub fn split_number(name: &str) -> Option<(&str, u32)> {
    let dot = name.rfind('.')?;
    let (base, digits) = (&name[..dot], &name[dot + 1..]);
    if dot == 0 || digits.len() < 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((base, digits.parse().ok()?))
}

/// Whether the file name is the first part of a numbered split set (`*.001`).
pub fn is_first_part(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()).and_then(split_number).is_some_and(|(_, n)| n == 1)
}

/// `x.part07.rar` -> (`x`, 7, 2): base name, volume number and digit width.
fn rar_part_name(name: &str) -> Option<(&str, u32, usize)> {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".rar")?;
    let i = stem.rfind(".part")?;
    let digits = &stem[i + 5..];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&name[..i], digits.parse().ok()?, digits.len()))
}

/// `x.r00` / `x.r01` (old-style continuation volumes) -> `x`.
fn rar_old_base(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    let ext = name[dot + 1..].to_ascii_lowercase();
    let d = ext.strip_prefix('r')?;
    (d.len() >= 2 && d.bytes().all(|b| b.is_ascii_digit())).then(|| &name[..dot])
}

/// The parts there are from number 1 on, `part` naming one by its number and digit width. `width` is the one the asked part has: a set
/// that outgrew its digits goes on with more of them (part9, part10), so from such a part the first is looked for with fewer, down to
/// `least`.
fn numbered(width: usize, least: usize, part: impl Fn(u32, usize) -> PathBuf) -> Vec<PathBuf> {
    let Some(width) = (least.min(width)..=width).rev().find(|w| part(1, *w).is_file()) else { return Vec::new() };
    (1..100_000u32).map(|i| part(i, width)).take_while(|p| p.is_file()).collect()
}

/// All existing parts of the numbered set the given path belongs to, in order (`.001`, `.002`,
/// ... up to the first gap). Works from any part's path. A path that is not a numbered part
/// yields just itself.
pub fn volume_set(first: &Path) -> Vec<PathBuf> {
    let Some(name) = first.file_name().and_then(|n| n.to_str()) else { return vec![first.to_path_buf()] };
    let dir = first.parent().unwrap_or(Path::new(""));
    // RAR sets: x.part1.rar, x.part2.rar ... / x.rar, x.r00, x.r01 ...
    if let Some((base, _, width)) = rar_part_name(name) {
        let out = numbered(width, 1, |i, width| dir.join(format!("{base}.part{i:0width$}.rar")));
        return if out.is_empty() { vec![first.to_path_buf()] } else { out };
    }
    let old_base = rar_old_base(name).or_else(|| name.to_ascii_lowercase().ends_with(".rar").then(|| &name[..name.len() - 4]));
    if let Some(base) = old_base {
        // (in capitals as the file asked for has them: where letter case counts, there is no "A.rar" beside an "A.RAR")
        let capital = name[base.len()..].starts_with(".R");
        let mut out = vec![dir.join(format!("{base}{}", if capital { ".RAR" } else { ".rar" }))];
        'outer: for letter in if capital { ['R', 'S'] } else { ['r', 's'] } {
            for i in 0..100u32 {
                let p = dir.join(format!("{base}.{letter}{i:02}"));
                if !p.is_file() {
                    break 'outer;
                }
                out.push(p);
            }
        }
        return out;
    }
    let Some((base, num)) = split_number(name) else {
        return vec![first.to_path_buf()];
    };
    let width = name.len() - base.len() - 1;
    let mut out = numbered(width, 3, |i, width| dir.join(format!("{base}.{i:0width$}")));
    if out.is_empty() {
        // e.g. only ".002" exists; fall back to what was asked for
        let _ = num;
        out.push(first.to_path_buf());
    }
    out
}

/// Chains several files into one seekable reader.
pub struct VolumeReader {
    parts: Vec<(File, u64)>,
    /// Absolute start offset of each part.
    starts: Vec<u64>,
    total: u64,
    pos: u64,
    /// The part last read from, and where its file is left, so reading on from there needs no search or seek.
    cur: usize,
    cursor: u64,
}

impl VolumeReader {
    pub fn open(paths: &[PathBuf]) -> io::Result<Self> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut starts = Vec::with_capacity(paths.len());
        let mut total = 0u64;
        for p in paths {
            let f = File::open(p)?;
            let len = f.metadata()?.len();
            starts.push(total);
            total += len;
            parts.push((f, len));
        }
        Ok(VolumeReader { parts, starts, total, pos: 0, cur: 0, cursor: 0 })
    }
}

impl Read for VolumeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total {
            return Ok(0);
        }
        // Reading on from where the last read stopped stays in that part, whose file is already
        // in place, or moves to the next part at a boundary (empty parts skipped). Anything else
        // means a seek landed elsewhere: the part containing `pos` is the last start <= pos.
        let (idx, off, seek) = if self.pos == self.starts[self.cur] + self.cursor {
            let (mut idx, mut off, mut seek) = (self.cur, self.cursor, false);
            while off >= self.parts[idx].1 {
                idx += 1;
                off = 0;
                seek = true;
            }
            (idx, off, seek)
        } else {
            let idx = self.starts.partition_point(|&s| s <= self.pos) - 1;
            (idx, self.pos - self.starts[idx], true)
        };
        let (file, len) = &mut self.parts[idx];
        let want = buf.len().min((*len - off) as usize);
        if want == 0 {
            return Ok(0);
        }
        if seek {
            file.seek(SeekFrom::Start(off))?;
            // (noted before the read: if that fails, the file is here and no longer where the last read left it)
            self.cur = idx;
            self.cursor = off;
        }
        let n = file.read(&mut buf[..want])?;
        self.cur = idx;
        self.cursor = off + n as u64;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for VolumeReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.total as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negatif konum"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Opens a plain file, or the chained parts when `path` is a `.001` part with siblings.
pub fn open_source(path: &Path) -> io::Result<Box<dyn ReadSeek>> {
    if is_first_part(path) {
        let set = volume_set(path);
        return Ok(Box::new(VolumeReader::open(&set)?));
    }
    Ok(Box::new(File::open(path)?))
}

/// Total size of the archive on disk (sum of all parts for a split set).
pub fn source_len(path: &Path) -> io::Result<u64> {
    if is_first_part(path) {
        let mut t = 0;
        for p in volume_set(path) {
            t += std::fs::metadata(p)?.len();
        }
        return Ok(t);
    }
    Ok(std::fs::metadata(path)?.len())
}

/// Writes an archive straight into its parts (`x.zip.001.rustyfiles.part`, ..., named `x.zip.001`, ... by [`VolumeWriter::finish`]), as one
/// `Write + Seek` file: zip goes back to fill in each entry's header, 7z its first 32 bytes.
pub(crate) struct VolumeWriter {
    /// The archive's name (`x.zip`), which the parts are named after.
    path: PathBuf,
    size: u64,
    parts: Vec<Written>,
    pos: u64,
    len: u64,
    open_max: usize,
    /// Counts the parts' uses, to close the one used longest ago.
    clock: u64,
}

/// At most this many parts are open at once (a Mac app may have 256 files open in all); a closed part is opened again to fill in
/// a header.
const OPEN_MAX: usize = 64;

struct Written {
    file: Option<File>,
    /// Where the file's own position is, so that a write following the last one needs no seek.
    cursor: u64,
    used: u64,
    /// The file made for the part, to know it again (see [`VolumeWriter::part`]).
    id: (u64, u64),
}

const ZEROS: [u8; 4096] = [0; 4096];

impl VolumeWriter {
    /// Parts of `size` bytes for the archive `path`; the first is made at once, so an unwritable folder fails before compressing.
    pub(crate) fn new(path: &Path, size: u64) -> io::Result<Self> {
        Self::with_open_max(path, size, OPEN_MAX)
    }

    fn with_open_max(path: &Path, size: u64, open_max: usize) -> io::Result<Self> {
        let mut w = VolumeWriter { path: path.to_path_buf(), size: size.max(1), parts: Vec::new(), pos: 0, len: 0, open_max: open_max.max(1), clock: 0 };
        w.part(0)?;
        Ok(w)
    }

    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Part `i`, open: made when it is the next one, opened again when it was closed.
    fn part(&mut self, i: usize) -> io::Result<&mut Written> {
        self.clock += 1;
        if self.parts.get(i).is_none_or(|p| p.file.is_none()) {
            if self.parts.iter().filter(|p| p.file.is_some()).count() >= self.open_max {
                if let Some(oldest) = self.parts.iter_mut().filter(|p| p.file.is_some()).min_by_key(|p| p.used) {
                    oldest.file = None;
                }
            }
            let path = part_name(&self.path, i, true);
            if i == self.parts.len() {
                let file = crate::create_part(&path).map_err(|e| at_path(e, &path))?;
                let id = file_id(&file)?;
                self.parts.push(Written { file: Some(file), cursor: 0, used: 0, id });
            } else {
                // only the file made for the part: another file, or a link, may have been put at its name since
                let file = File::options().write(true).open(&path).map_err(|e| at_path(e, &path))?;
                if file_id(&file)? != self.parts[i].id {
                    return Err(io::Error::other(cannot_save(&path)));
                }
                self.parts[i].file = Some(file);
                self.parts[i].cursor = 0;
            }
        }
        let p = &mut self.parts[i];
        p.used = self.clock;
        Ok(p)
    }

    /// Writes what fits of `buf` into the part that `at` falls in (`at` is not past the end).
    fn put(&mut self, at: u64, buf: &[u8]) -> io::Result<usize> {
        let off = at % self.size;
        let n = (buf.len() as u64).min(self.size - off) as usize;
        let p = self.part((at / self.size) as usize)?;
        let file = p.file.as_mut().expect("part() leaves it open");
        if p.cursor != off {
            file.seek(SeekFrom::Start(off))?;
        }
        file.write_all(&buf[..n])?;
        p.cursor = off + n as u64;
        self.len = self.len.max(at + n as u64);
        Ok(n)
    }

    /// Closes the parts and names them `x.zip.001` and on (`x.zip` when there is only one); returns the first. A name taken
    /// meanwhile is not written over: that is an error, and the parts are removed.
    pub(crate) fn finish(mut self) -> io::Result<PathBuf> {
        for p in &mut self.parts {
            p.file = None;
        }
        let names: Vec<(PathBuf, PathBuf)> = match self.parts.len() {
            1 => vec![(part_name(&self.path, 0, true), self.path.clone())],
            n => (0..n).map(|i| (part_name(&self.path, i, true), part_name(&self.path, i, false))).collect(),
        };
        let mut renamed = 0;
        let mut rename_all = || -> io::Result<()> {
            // another file put at a part's name since is not ours to name: the archive would be made of it
            if let Some((i, _)) = self.parts.iter().enumerate().find(|(i, p)| !is_file(&names[*i].0, p.id)) {
                return Err(io::Error::other(cannot_save(&names[i].0)));
            }
            // Check the whole set before moving any part. Even a single part can find its name taken since the start (#2241).
            if names.len() > 1 {
                if let Some((_, taken)) = names.iter().find(|(_, to)| fs::symlink_metadata(to).is_ok()) {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, cannot_save(taken)));
                }
            }
            for (from, to) in &names {
                crate::rename_new(from, to).map_err(|e| at_path(e, to))?;
                renamed += 1;
            }
            Ok(())
        };
        if let Err(e) = rename_all() {
            for (i, (from, to)) in names.iter().enumerate() {
                let at = if i < renamed { to } else { from };
                if is_file(at, self.parts[i].id) {
                    let _ = fs::remove_file(at);
                }
            }
            return Err(e);
        }
        Ok(names[0].1.clone())
    }

    /// Removes the parts written so far (the archive failed or was cancelled).
    pub(crate) fn discard(mut self) {
        for p in &mut self.parts {
            p.file = None;
        }
        for i in 0..self.parts.len() {
            let at = part_name(&self.path, i, true);
            if is_file(&at, self.parts[i].id) {
                let _ = fs::remove_file(at);
            }
        }
    }
}

impl Write for VolumeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        // 7z begins past its header: the gap is zeros
        while self.len < self.pos {
            let gap = (self.pos - self.len).min(ZEROS.len() as u64) as usize;
            self.put(self.len, &ZEROS[..gap])?;
        }
        let n = self.put(self.pos, buf)?;
        self.pos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        for p in &mut self.parts {
            if let Some(f) = &mut p.file {
                f.flush()?;
            }
        }
        Ok(())
    }
}

impl Seek for VolumeWriter {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.len as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "negatif konum"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Part `i` (from 0) of the archive `path`: `x.zip.001`, or `x.zip.001.rustyfiles.part` while it is written.
fn part_name(path: &Path, i: usize, writing: bool) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(format!(".{:03}", i + 1));
    let named = PathBuf::from(s);
    if writing { crate::part_path(&named) } else { named }
}

/// Removes the parts a stopped run left at the archive's names, which would otherwise be packed into the new archive.
pub(crate) fn remove_leftover_parts(path: &Path) {
    for i in 0.. {
        if fs::remove_file(part_name(path, i, true)).is_err() {
            break;
        }
    }
}

fn cannot_save(path: &Path) -> String {
    crate::tr::tr("Arşiv kaydedilemedi: {path}").replace("{path}", &path.display().to_string())
}

fn at_path(e: io::Error, path: &Path) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", cannot_save(path)))
}

/// Whether the file at `path` is still the one that had `id` ([`file_id`]). One that cannot be opened is not taken for it.
pub(super) fn is_file(path: &Path, id: (u64, u64)) -> bool {
    File::open(path).and_then(|f| file_id(&f)).is_ok_and(|now| now == id)
}

/// What tells a file from any other: its device and inode, on Windows its volume and its index there.
#[cfg(unix)]
pub(super) fn file_id(f: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
pub(super) fn file_id(f: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }?;
    Ok((u64::from(info.dwVolumeSerialNumber), u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn tmp(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!("rf-volume-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_rar_named_in_capitals_is_found_as_it_is_written() {
        let d = tmp("capitals");
        let files = ["OLD.RAR", "OLD.R00", "OLD.R01", "ONE.RAR", "low.rar", "low.r00"].map(|n| d.join(n));
        files.iter().for_each(|p| fs::write(p, b"x").unwrap());
        assert_eq!(volume_set(&files[0]), files[..3]);
        assert_eq!(volume_set(&files[2]), files[..3]);
        assert_eq!(volume_set(&files[3]), files[3..4]);
        assert_eq!(volume_set(&files[5]), files[4..]);
        let _ = fs::remove_dir_all(&d);
    }

    /// Written in order, back into closed parts (two open at most), begun past the start as 7z begins: the parts hold one file.
    #[test]
    fn the_parts_hold_what_one_file_would() {
        let dir = tmp("parts");
        let path = dir.join("a.zip");
        let mut w = VolumeWriter::with_open_max(&path, 10, 2).unwrap();
        w.seek(SeekFrom::Start(4)).unwrap();
        let body: Vec<u8> = (1..=33u8).collect();
        for chunk in body.chunks(7) {
            w.write_all(chunk).unwrap();
        }
        let mut want = vec![0u8; 4];
        want.extend_from_slice(&body);
        // a header filled in across the first two parts, both closed by now
        w.seek(SeekFrom::Start(8)).unwrap();
        w.write_all(b"HEADER").unwrap();
        want[8..14].copy_from_slice(b"HEADER");
        w.seek(SeekFrom::Start(0)).unwrap();
        w.write_all(b"7z").unwrap();
        want[..2].copy_from_slice(b"7z");
        assert_eq!(w.seek(SeekFrom::End(0)).unwrap(), 37);
        w.write_all(b"!").unwrap();
        want.push(b'!');
        assert_eq!(w.len(), 38);
        assert_eq!(names_in(&dir), ["a.zip.001.rustyfiles.part", "a.zip.002.rustyfiles.part", "a.zip.003.rustyfiles.part", "a.zip.004.rustyfiles.part"]);
        let first = w.finish().unwrap();
        assert_eq!(first, dir.join("a.zip.001"));
        assert_eq!(names_in(&dir), ["a.zip.001", "a.zip.002", "a.zip.003", "a.zip.004"]);
        assert_eq!(fs::metadata(dir.join("a.zip.004")).unwrap().len(), 8);
        let mut got = Vec::new();
        VolumeReader::open(&volume_set(&first)).unwrap().read_to_end(&mut got).unwrap();
        assert_eq!(got, want);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Read straight through in small pieces, then by jumps: the bytes are the parts joined, empty part and short last part included.
    #[test]
    fn reading_the_parts_straight_through_and_by_jumps() {
        let dir = tmp("reader");
        let want: Vec<u8> = (0..13u8).collect();
        let paths: Vec<PathBuf> = [5usize, 0, 5, 3].iter().enumerate().map(|(i, n)| dir.join(format!("a.7z.{:03}", i + 1))).collect();
        let mut at = 0;
        for (path, n) in paths.iter().zip([5usize, 0, 5, 3]) {
            fs::write(path, &want[at..at + n]).unwrap();
            at += n;
        }
        let mut r = VolumeReader::open(&paths).unwrap();
        let mut got = Vec::new();
        let mut buf = [0u8; 2];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, want);
        // jumps: into the middle, back to the start, onto a part boundary, and by a step from there
        for (from, take) in [(SeekFrom::Start(7), 4usize), (SeekFrom::Start(0), 3), (SeekFrom::Start(5), 5), (SeekFrom::Current(-2), 2), (SeekFrom::End(-1), 1)] {
            let at = r.seek(from).unwrap() as usize;
            let mut buf = [0u8; 8];
            r.read_exact(&mut buf[..take]).unwrap();
            assert_eq!(&buf[..take], &want[at..at + take], "at {at}");
        }
        // the short last part gives what is left, then nothing, however big the buffer
        r.seek(SeekFrom::Start(11)).unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(r.read(&mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], &want[11..]);
        assert_eq!(r.read(&mut buf).unwrap(), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_set_is_whole_from_a_part_with_more_digits() {
        let d = std::env::temp_dir().join(format!("rf-volume-digits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let rar: Vec<PathBuf> = (1..=11).map(|i| d.join(format!("a.part{i}.rar"))).collect();
        let padded: Vec<PathBuf> = (1..=11).map(|i| d.join(format!("b.part{i:02}.rar"))).collect();
        let split: Vec<PathBuf> = (1..=1001).map(|i| d.join(format!("c.7z.{i:03}"))).collect();
        rar.iter().chain(&padded).chain(&split).for_each(|p| fs::write(p, b"x").unwrap());
        let found = [volume_set(&rar[10]), volume_set(&rar[2]), volume_set(&padded[10]), volume_set(&split[1000])];
        let _ = fs::remove_dir_all(&d);
        assert_eq!(found, [rar.clone(), rar, padded, split]);
    }

    /// An archive that fills one part exactly is that part, under the archive's own name.
    #[test]
    fn one_part_is_the_archive() {
        let dir = tmp("one");
        let path = dir.join("a.7z");
        let mut w = VolumeWriter::new(&path, 100).unwrap();
        w.write_all(&[7; 100]).unwrap();
        assert_eq!(w.finish().unwrap(), path);
        assert_eq!(names_in(&dir), ["a.7z"]);
        assert_eq!(fs::read(&path).unwrap(), [7; 100]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// A part replaced by another file after it was closed is not written to: the archive fails, the other file keeps its bytes.
    #[test]
    fn a_part_replaced_by_someone_else_is_left_alone() {
        let dir = tmp("swap");
        let path = dir.join("a.zip");
        let mut w = VolumeWriter::with_open_max(&path, 10, 1).unwrap();
        w.write_all(&[1; 25]).unwrap();
        let first = dir.join("a.zip.001.rustyfiles.part");
        fs::write(dir.join("other"), b"not the archive's").unwrap();
        fs::rename(dir.join("other"), &first).unwrap();
        w.seek(SeekFrom::Start(0)).unwrap();
        let e = w.write_all(b"PK").unwrap_err();
        assert!(e.to_string().contains("a.zip.001.rustyfiles.part"), "{e}");
        w.discard();
        assert_eq!(names_in(&dir), ["a.zip.001.rustyfiles.part"], "the archive's own parts go, the other file stays");
        assert_eq!(fs::read(&first).unwrap(), b"not the archive's");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The same when the parts are all written: the other file does not become a part of the archive.
    #[test]
    fn a_part_replaced_before_the_end_is_not_named() {
        let dir = tmp("swap-end");
        let path = dir.join("a.zip");
        let mut w = VolumeWriter::with_open_max(&path, 10, 1).unwrap();
        w.write_all(&[1; 25]).unwrap();
        let first = dir.join("a.zip.001.rustyfiles.part");
        fs::write(dir.join("other"), b"not the archive's").unwrap();
        fs::rename(dir.join("other"), &first).unwrap();
        assert!(w.finish().is_err());
        assert_eq!(names_in(&dir), ["a.zip.001.rustyfiles.part"]);
        assert_eq!(fs::read(&first).unwrap(), b"not the archive's");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A part's name taken by the time the parts are named (a part of an older set) is not written over.
    #[test]
    fn a_taken_name_is_not_written_over() {
        let dir = tmp("taken");
        let path = dir.join("a.zip");
        let mut w = VolumeWriter::new(&path, 4).unwrap();
        w.write_all(b"0123456789").unwrap();
        fs::write(dir.join("a.zip.002"), b"older set").unwrap();
        assert!(w.finish().is_err());
        assert_eq!(names_in(&dir), ["a.zip.002"]);
        assert_eq!(fs::read(dir.join("a.zip.002")).unwrap(), b"older set");
        let mut single = VolumeWriter::new(&path, 100).unwrap();
        single.write_all(b"fits").unwrap();
        fs::write(&path, b"taken").unwrap();
        assert!(single.finish().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"taken");
        assert_eq!(names_in(&dir), ["a.zip", "a.zip.002"]);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The parts of a failed archive go, and so do those a run that stopped halfway left; nothing else does.
    #[test]
    fn discarded_and_leftover_parts_are_removed() {
        let dir = tmp("left");
        let path = dir.join("a.tar");
        let mut w = VolumeWriter::new(&path, 4).unwrap();
        w.write_all(b"0123456789").unwrap();
        assert_eq!(names_in(&dir).len(), 3);
        w.discard();
        assert!(names_in(&dir).is_empty());
        for n in ["a.tar.001.rustyfiles.part", "a.tar.002.rustyfiles.part", "a.tar.001", "a.tar.004.rustyfiles.part", "b.tar.001.rustyfiles.part"] {
            fs::write(dir.join(n), b"x").unwrap();
        }
        remove_leftover_parts(&path);
        assert_eq!(names_in(&dir), ["a.tar.001", "a.tar.004.rustyfiles.part", "b.tar.001.rustyfiles.part"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
