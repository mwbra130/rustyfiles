//! The symbolic links and Unix permissions of what is extracted (Windows has neither: links are skipped there).
//!
//! An archive can come from anyone. So a link is made only when every file is written, and nothing is ever written through one; only when
//! what it points to stays in the destination, wherever the other links on the way lead; and never in the place of something else.
//!
//! When only some items are extracted, each can be moved on without the folders above it (a drag, a copy): its links have to stay in the
//! folder that item is in.
//!
//! A link is checked where it is made. When the files are then moved to another folder (`extract_asking` with a tar, a drag or a copy out of
//! an archive), a link that was in that folder before can be on the way of one made here, and lead it outside: [`recheck_links`] looks
//! again there. Not covered: a copy that another program pastes, and copies out of an archive in the Linux app.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;

use super::{ExtractStats, Only, quarantine, unique_path, unlinked, zone::Mark};

/// The longest target a link can have (Linux; macOS stops at 1024).
const LONGEST: u64 = 4096;

/// Links followed one after the other at most, as macOS does: past it they go round in a circle.
const HOPS: u32 = 32;

#[cfg(not(windows))]
use std::os::unix::fs::symlink;

#[cfg(windows)]
fn symlink(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The attributes of a RAR member as a ZIP or 7z has them: a Unix mode in the upper half. rarchive does not say which system made it, but
/// Windows' own flags never look like one: the kind of the member would be right, and "temporary" set where the owner's read bit is.
///
/// What a link points to is the data of the member up to RAR 4. In RAR 5 it is in a record that rarchive does not hand over: such a link
/// stays without a mode, and is left out.
pub(crate) fn attributes_of_rar(e: &rarchive::Entry) -> u64 {
    let kind = match (e.is_dir, e.is_link) {
        (true, _) => 0o040000,
        // (the unpack version: 15 to 36 up to RAR 4)
        (_, true) if e.algo >= 15 => 0o120000,
        (_, true) => return 0,
        _ => 0o100000,
    };
    let unix = e.attributes <= 0xFFFF && e.attributes & 0o170000 == kind && e.attributes & 0o400 != 0;
    if unix { e.attributes << 16 } else { 0 }
}

/// Whether a member is a link by its attributes: a Unix mode is in their upper half.
pub(crate) fn is_link(attributes: u64) -> bool {
    (attributes >> 16) & 0o170000 == 0o120000
}

/// Whether the target of a link can be `size` bytes long.
pub(crate) fn fits(size: u64) -> bool {
    (1..=LONGEST).contains(&size)
}

/// Whether a link whose target is `size` bytes long can be made here; if not, it counts as skipped.
pub(crate) fn can_make(size: u64) -> bool {
    cfg!(not(windows)) && fits(size)
}

/// The Unix mode of a member by its attributes, when it has one.
pub(crate) fn mode_of(attributes: u64) -> Option<u32> {
    let mode = (attributes >> 16) as u32 & 0xFFFF;
    let known = match mode & 0o170000 {
        0o100000 | 0o040000 => true,
        // some programs store the permissions alone; Windows' own flags up there never have the owner's read bit
        0 => mode & 0o400 != 0,
        _ => false,
    };
    (cfg!(not(windows)) && known).then_some(mode)
}

/// Gives a file or folder just made its permissions: no more than the umask leaves it (as tar does), never the set-user, set-group and
/// sticky bits, and its owner can always read and change it, and open a folder.
pub(crate) fn set_mode(made: &File, mode: Option<u32>) {
    #[cfg(not(windows))]
    if let (Some(mode), Ok(m)) = (mode, made.metadata()) {
        use std::os::unix::fs::PermissionsExt;
        let new = m.permissions().mode();
        // (a new file has no execute bits, whatever the umask: they go with the read bits)
        let left = new | (new & 0o444) >> 2;
        let owner = if m.is_dir() { 0o700 } else { 0o600 };
        let _ = made.set_permissions(fs::Permissions::from_mode(mode & left & 0o777 | owner));
    }
    #[cfg(windows)]
    let _ = (made, mode);
}

/// The links of an archive, each with what it points to, until every file is written; and the folders it made with their dates,
/// which every file written into them would change.
#[derive(Default)]
pub(crate) struct Links(Vec<(PathBuf, PathBuf)>, Vec<(PathBuf, SystemTime)>);

impl Links {
    pub(crate) fn add(&mut self, rel: PathBuf, to: Vec<u8>) {
        #[cfg(not(windows))]
        let to = <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(to);
        #[cfg(windows)]
        let to = String::from_utf8_lossy(&to).into_owned();
        self.0.push((rel, to.into()));
    }

    /// A folder the extraction made, and the date the archive has for it.
    pub(crate) fn folder(&mut self, path: PathBuf, date: Option<SystemTime>) {
        // (Windows does not open a folder like a file; there it keeps the date it was made)
        if cfg!(not(windows)) {
            self.1.extend(date.map(|d| (path, d)));
        }
    }

    /// Makes them; the ones left out are counted as skipped.
    pub(crate) fn make(self, dest: &Path, only: &Only, mark: &Mark, relinked: &mut HashMap<PathBuf, PathBuf>, stats: &mut ExtractStats) -> Result<()> {
        let mut made = Vec::new();
        // parent folders already made in this pass: many links in one folder ask the system to make it once
        let mut parents: HashSet<PathBuf> = HashSet::new();
        for (rel, to) in self.0 {
            let at = unlinked(dest, &rel, false, relinked)?;
            let dir = at.parent().unwrap_or(Path::new(""));
            let above = only.above(&rel);
            let (top, dir): (PathBuf, PathBuf) = (dest.join(dir.iter().take(above).collect::<PathBuf>()), dir.iter().skip(above).collect());
            let wanted = only.settle(&rel, dest.join(&at)).0;
            let path = unique_path(&wanted, true);
            // (a disk that has no links refuses: the files stay, the link is left out)
            let parent = top.join(&dir);
            let parent_ready = inside(&top, &dir, &to, false) && (parents.contains(&parent) || quarantine::create_dir_all(mark, &parent).is_ok());
            if parent_ready {
                parents.insert(parent);
            }
            if parent_ready && symlink(&to, &path).is_ok() {
                quarantine::path(mark, &path);
                stats.renamed += u64::from(path != wanted);
                made.push((path, top, dir, to, only.picked(&rel)));
            } else {
                stats.skipped += 1;
            }
        }
        // again, with all of them there: the disk says which links are on the way, and one made later can be (also by a name in other letters)
        for (path, top, dir, to, picked) in made {
            // (a link selected on its own opens nothing without what it leads to: it is left out, so the app can say so)
            if inside(&top, &dir, &to, true) && (!picked || path.exists()) {
                stats.files += 1;
            } else {
                let _ = fs::remove_file(&path);
                stats.skipped += 1;
            }
        }
        for (path, date) in self.1 {
            let _ = File::open(&path).and_then(|d| d.set_modified(date));
        }
        Ok(())
    }
}

/// Looks at the links among `items` again, now that they are in the folder `dest`: one that leads outside from here is deleted. `items` are
/// what an extraction just brought there (new files, links and folders), nothing that was there before. Returns how many links went.
pub fn recheck_links(dest: &Path, items: &[PathBuf]) -> u64 {
    let (mut gone, mut left) = (0, if cfg!(windows) { Vec::new() } else { items.to_vec() });
    while let Some(p) = left.pop() {
        let Ok(kind) = fs::symlink_metadata(&p).map(|m| m.file_type()) else { continue };
        if kind.is_dir() {
            left.extend(fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()));
        } else if kind.is_symlink()
            && let (Ok(to), Some(Ok(dir))) = (fs::read_link(&p), p.parent().map(|d| d.strip_prefix(dest)))
            && !inside(dest, dir, &to, true)
        {
            gone += u64::from(fs::remove_file(&p).is_ok());
        }
    }
    gone
}

/// Whether a link in the folder `dir` of `dest` that points to `to` stays in `dest`; `all`: the links of the archive are there.
fn inside(dest: &Path, dir: &Path, to: &Path, all: bool) -> bool {
    let mut hops = HOPS;
    lands(dest, dir.to_path_buf(), to, all, &mut hops).is_some()
}

/// Where `to` leads from the folder `at`, both in `dest`, through every link on the way; `None` when that is outside.
fn lands(dest: &Path, mut at: PathBuf, to: &Path, all: bool, hops: &mut u32) -> Option<PathBuf> {
    for part in to.components() {
        match part {
            Component::CurDir => {}
            // (up from a name that is still not there: a link put there later, by another archive, would say where that is)
            Component::ParentDir if all && fs::symlink_metadata(dest.join(&at)).is_err() => return None,
            Component::ParentDir if at.pop() => {}
            Component::Normal(name) => {
                at.push(name);
                // read as text, `link/..` is the folder the link is in; followed, it is the one above what the link leads to
                if let Ok(next) = fs::read_link(dest.join(&at)) {
                    *hops = hops.checked_sub(1)?;
                    at.pop();
                    at = lands(dest, at, &next, all, hops)?;
                }
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(at)
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs::{self, File};
    use std::io::{Cursor, Write};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};

    use crate::{ExtractStats, Options, extract, extract_with, parwrite};

    const FILE: u32 = 0o100000;
    const DIR: u32 = 0o040000;
    const LINK: u32 = 0o120000;

    /// A member: its name, its Unix mode with the file type, and its bytes (for a link, what it points to).
    type Member<'a> = (&'a str, u32, &'a str);

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-links-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn make_zip(path: &Path, members: &[Member]) {
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default();
        for (name, mode, data) in members {
            if *mode & DIR == DIR {
                zw.add_directory(*name, o).unwrap();
            } else {
                zw.start_file(*name, o).unwrap();
                zw.write_all(data.as_bytes()).unwrap();
            }
        }
        let mut z = zw.finish().unwrap().into_inner();
        // the modes go straight into the directory at the end: the zip crate writes no set-uid bit
        let mut at = u32::from_le_bytes(z[z.len() - 6..z.len() - 2].try_into().unwrap()) as usize;
        for (_, mode, _) in members {
            assert_eq!(&z[at..at + 4], b"PK\x01\x02");
            z[at + 5] = 3;
            z[at + 38..at + 42].copy_from_slice(&(mode << 16).to_le_bytes());
            let len = |o: usize| u16::from_le_bytes([z[at + o], z[at + o + 1]]) as usize;
            at += 46 + len(28) + len(30) + len(32);
        }
        fs::write(path, z).unwrap();
    }

    /// Solid, so its small files go through the pool of writers.
    fn make_7z(path: &Path, members: &[Member]) {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter, SourceReader};
        let mut sw = ArchiveWriter::create(path).unwrap();
        let (mut entries, mut data) = (Vec::new(), Vec::new());
        for (name, mode, bytes) in members {
            let dir = *mode & DIR == DIR;
            let mut e = if dir { ArchiveEntry::new_directory(name) } else { ArchiveEntry::new_file(name) };
            e.has_windows_attributes = true;
            e.windows_attributes = (mode << 16) | 0x8000 | if dir { 0x10 } else { 0x20 };
            if dir {
                sw.push_archive_entry::<&[u8]>(e, None).unwrap();
            } else {
                entries.push(e);
                data.push(SourceReader::new(bytes.as_bytes()));
            }
        }
        if !entries.is_empty() {
            sw.push_archive_entries(entries, data).unwrap();
        }
        sw.finish().unwrap();
    }

    fn make_tar(path: &Path, members: &[Member]) {
        let mut tb = tar::Builder::new(File::create(path).unwrap());
        for (name, mode, data) in members {
            let mut h = tar::Header::new_gnu();
            h.set_mode(mode & 0o7777);
            h.set_size(0);
            if *mode & LINK == LINK {
                h.set_entry_type(tar::EntryType::Symlink);
                tb.append_link(&mut h, name, data).unwrap();
            } else if *mode & DIR == DIR {
                h.set_entry_type(tar::EntryType::Directory);
                tb.append_data(&mut h, name, &b""[..]).unwrap();
            } else {
                h.set_size(data.len() as u64);
                tb.append_data(&mut h, name, data.as_bytes()).unwrap();
            }
        }
        tb.into_inner().unwrap();
    }

    fn make_rar(path: &Path, members: &[Member]) {
        let members: Vec<Member> = members.iter().map(|&(name, mode, data)| (name.trim_end_matches('/'), mode, data)).collect();
        fs::write(path, crate::rar::fixture::rar4(&members)).unwrap();
    }

    /// The same members as a ZIP, a 7z, a tar and a RAR 4.
    fn archives(dir: &Path, members: &[Member]) -> Vec<PathBuf> {
        let at = ["a.zip", "a.7z", "a.tar", "a.rar"].map(|n| dir.join(n));
        make_zip(&at[0], members);
        make_7z(&at[1], members);
        make_tar(&at[2], members);
        make_rar(&at[3], members);
        at.to_vec()
    }

    /// A path of its own for each archive: `a.zip-out`, `a.7z-out`.
    fn beside(arch: &Path, tag: &str) -> PathBuf {
        arch.with_file_name(format!("{}-{tag}", arch.file_name().unwrap().display()))
    }

    fn unpack(arch: &Path, dest: &Path) -> ExtractStats {
        extract(arch, dest, &mut |_| {}, &|| false).unwrap()
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    /// What this user's umask takes away.
    fn umask(dir: &Path) -> u32 {
        let d = dir.join("umask");
        fs::create_dir(&d).unwrap();
        0o777 & !mode(&d)
    }

    #[test]
    fn links_are_made_and_permissions_set() {
        let out = tmp("made");
        let umask = umask(&out);
        let big = "b".repeat(parwrite::SMALL as usize + 1);
        // the links come before what they lead to; Lib goes through another link, as in every macOS framework
        let members = [
            ("app/run", LINK | 0o755, "bin/run.sh"),
            ("app/Lib", LINK | 0o755, "Versions/Current/Lib"),
            ("app/Versions/Current", LINK | 0o755, "A"),
            ("app/gone", LINK | 0o755, "not here"),
            ("app/", DIR | 0o755, ""),
            ("app/bin/", DIR | 0o555, ""),
            ("app/bin/up", LINK | 0o755, ".."),
            ("app/bin/run.sh", FILE | 0o755, "#!/bin/sh\n"),
            ("app/shared/", DIR | 0o1777, ""),
            ("app/Versions/A/Lib", FILE | 0o755, "lib"),
            ("app/secret.txt", FILE | 0o600, "s"),
            ("app/read-only.txt", FILE | 0o444, "r"),
            ("app/nobody.txt", FILE, "n"),
            ("app/set-ids.sh", FILE | 0o6755, "i"),
            ("app/anyone.txt", FILE | 0o666, "a"),
            ("app/big.bin", FILE | 0o750, big.as_str()),
        ];
        for arch in archives(&out, &members) {
            let dest = beside(&arch, "out");
            let st = unpack(&arch, &dest);
            let what = arch.display();
            assert_eq!((st.files, st.dirs, st.skipped, st.renamed), (13, 3, 0, 0), "{what}");
            for (name, _, to) in members.iter().filter(|m| m.1 & LINK == LINK) {
                assert_eq!(fs::read_link(dest.join(name)).unwrap(), Path::new(to), "{what}: {name}");
            }
            assert_eq!(fs::read(dest.join("app/run")).unwrap(), b"#!/bin/sh\n", "{what}");
            assert_eq!(fs::read(dest.join("app/Lib")).unwrap(), b"lib", "{what}");
            // the owner reads and writes everything; the set-user, set-group and sticky bits are gone; the umask holds, as for tar
            for (name, want) in [
                ("app", 0o755),
                ("app/bin", 0o755),
                ("app/bin/run.sh", 0o755),
                ("app/shared", 0o777),
                ("app/secret.txt", 0o600),
                ("app/read-only.txt", 0o644),
                ("app/nobody.txt", 0o600),
                ("app/set-ids.sh", 0o755),
                ("app/anyone.txt", 0o666),
                ("app/big.bin", 0o750),
            ] {
                // (a RAR's file that not even its owner may read can be one from Windows by its attributes: it gets the usual permissions)
                let want = if name == "app/nobody.txt" && arch.extension().unwrap() == "rar" { 0o666 } else { want };
                assert_eq!(mode(&dest.join(name)), want & !umask, "{what}: {name}");
            }
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// RAR 5: the permissions are set, and only for a member made on Unix.
    #[test]
    fn a_rar_5_from_unix_keeps_its_permissions() {
        use crate::rar::fixture::{Item, volume};
        let out = tmp("rar5");
        let umask = umask(&out);
        let arch = out.join("a.rar");
        let big = vec![b'b'; parwrite::SMALL as usize + 1];
        // 0x8020: a file on a Windows server whose disk checks its data; 0x4010: an encrypted folder there
        let items = [
            Item::Unix("bin", DIR | 0o700, b""),
            Item::Unix("bin/run.sh", FILE | 0o4755, b"#!/bin/sh\n"),
            Item::Unix("bin/big", FILE | 0o750, &big),
            Item::Unix("secret.txt", FILE | 0o600, b"s"),
            Item::Unix("server.txt", 0x8020, b"w"),
            Item::Unix("vault", 0x4010, b""),
            Item::Unix("plain.txt", 0x20, b"w"),
            Item::File("old.txt", b"o"),
        ];
        fs::write(&arch, volume(&items, 0, false)).unwrap();
        let dest = out.join("out");
        let st = unpack(&arch, &dest);
        assert_eq!((st.files, st.dirs, st.skipped), (6, 2, 0));
        for (name, want) in [("bin", 0o700), ("bin/run.sh", 0o755), ("bin/big", 0o750), ("secret.txt", 0o600), ("server.txt", 0o666), ("vault", 0o777), ("plain.txt", 0o666), ("old.txt", 0o666)] {
            assert_eq!(mode(&dest.join(name)), want & !umask, "{name}");
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// Every link below `dir` that leads anywhere, with where that is.
    fn lead_to(dir: &Path, found: &mut Vec<(PathBuf, PathBuf)>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let m = fs::symlink_metadata(&p).unwrap();
            if m.is_dir() {
                lead_to(&p, found);
            } else if m.file_type().is_symlink()
                && let Ok(to) = fs::canonicalize(&p)
            {
                found.push((p, to));
            }
        }
    }

    /// Extracts `members` from each kind of archive, in their order and the other way round, and checks that nothing left the
    /// destination; then `check` gets the destination and the stats.
    fn attack(tag: &str, members: &[Member], check: &dyn Fn(&Path, ExtractStats, &str)) {
        let back: Vec<Member> = members.iter().rev().copied().collect();
        for (order, members) in [("given", members), ("reversed", &back[..])] {
            let out = tmp(&format!("{tag}-{order}"));
            for arch in archives(&out, members) {
                let what = format!("{tag}, {order} order, {}", arch.extension().unwrap().display());
                let box_ = beside(&arch, "box");
                let (dest, outside) = (box_.join("dest"), box_.join("outside"));
                fs::create_dir_all(&dest).unwrap();
                fs::create_dir_all(&outside).unwrap();
                fs::write(outside.join("victim.txt"), b"keep me").unwrap();
                // one link out of the destination was there before
                symlink("../outside", dest.join("here")).unwrap();
                let st = unpack(&arch, &dest);
                fs::remove_file(dest.join("here")).unwrap();
                assert_eq!(fs::read(outside.join("victim.txt")).unwrap(), b"keep me", "{what}");
                assert_eq!(fs::read_dir(&outside).unwrap().count(), 1, "{what}: something was written outside");
                let mut links = Vec::new();
                lead_to(&dest, &mut links);
                let inside = fs::canonicalize(&dest).unwrap();
                assert!(links.iter().all(|(_, to)| to.starts_with(&inside)), "{what}: {links:?}");
                check(&dest, st, &what);
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    fn missing(p: PathBuf) -> bool {
        fs::symlink_metadata(p).is_err()
    }

    #[test]
    fn a_link_to_an_absolute_path_is_left_out() {
        attack("absolute", &[("abs", LINK | 0o777, "/etc/hosts"), ("ok.txt", FILE | 0o644, "ok")], &|dest, st, what| {
            assert_eq!((st.files, st.skipped), (1, 1), "{what}");
            assert!(missing(dest.join("abs")), "{what}");
        });
    }

    #[test]
    fn a_link_up_out_of_the_destination_is_left_out() {
        let members = [
            ("up", LINK | 0o777, "../outside"),
            ("a/b/up", LINK | 0o777, "../../../outside/victim.txt"),
            ("a/down-and-up", LINK | 0o777, "b/../../../outside"),
            ("a/b/top", LINK | 0o777, "../.."),
        ];
        attack("up", &members, &|dest, st, what| {
            assert_eq!((st.files, st.skipped), (1, 3), "{what}");
            assert_eq!(fs::read_link(dest.join("a/b/top")).unwrap(), Path::new("../.."), "{what}");
        });
    }

    #[test]
    fn a_file_inside_a_link_is_never_written_through_it() {
        attack("through-out", &[("sub", LINK | 0o777, "../outside"), ("sub/x.txt", FILE | 0o644, "x")], &|dest, st, what| {
            assert_eq!((st.files, st.skipped), (1, 1), "{what}");
            assert!(fs::symlink_metadata(dest.join("sub")).unwrap().is_dir(), "{what}");
            assert_eq!(fs::read(dest.join("sub/x.txt")).unwrap(), b"x", "{what}");
        });
        // a link that stays inside gets a free name: the folder the file needs has its own
        let members = [("real/", DIR | 0o755, ""), ("sub", LINK | 0o777, "real"), ("sub/x.txt", FILE | 0o644, "x")];
        attack("through-in", &members, &|dest, st, what| {
            assert_eq!((st.files, st.skipped, st.renamed), (2, 0, 1), "{what}");
            assert!(missing(dest.join("real/x.txt")), "{what}");
            assert_eq!(fs::read(dest.join("sub/x.txt")).unwrap(), b"x", "{what}");
            assert_eq!(fs::read_link(dest.join("sub (2)")).unwrap(), Path::new("real"), "{what}");
        });
        // the same with a link in the place of the file's folder: the link inside it is made in a folder of its own
        attack("link-in-link", &[("d", LINK | 0o777, "."), ("d/e", LINK | 0o777, "..")], &|_, st, what| assert_eq!((st.files, st.skipped), (2, 0), "{what}"));
    }

    #[test]
    fn a_link_out_through_another_link_is_left_out() {
        // each alone looks harmless: top is the destination itself, and out, read as text, is a/b/c/outside
        let members = [("a/b/c/top", LINK | 0o777, "../../.."), ("out", LINK | 0o777, "a/b/c/top/../outside")];
        attack("chain", &members, &|dest, st, what| {
            assert_eq!((st.files, st.skipped), (1, 1), "{what}");
            assert!(missing(dest.join("out")), "{what}");
        });
        // the same name in other letters is the same link on most Macs (checked by `attack`: where it is not, the link leads nowhere)
        let members = [("a/b/c/top", LINK | 0o777, "../../.."), ("out", LINK | 0o777, "A/B/C/TOP/../outside")];
        attack("chain-letters", &members, &|_, _, _| {});
        // through a link that was in the destination before
        attack("chain-there", &[("through", LINK | 0o777, "here/victim.txt")], &|dest, st, what| {
            assert_eq!((st.files, st.skipped), (0, 1), "{what}");
            assert!(missing(dest.join("through")), "{what}");
        });
    }

    /// Two archives in one folder: up from a name that is not there stays inside, until the second one makes that name a link.
    #[test]
    fn a_link_that_a_second_archive_would_turn_outwards_is_left_out() {
        let (out, other) = (tmp("turn-first"), tmp("turn-second"));
        let first = archives(&out, &[("turn", LINK | 0o777, "gone/.."), ("later", LINK | 0o777, "gone/x.txt")]);
        let second = archives(&other, &[("gone", LINK | 0o777, "."), ("x.txt", FILE | 0o644, "x")]);
        for (one, two) in first.iter().zip(&second) {
            let dest = beside(one, "out");
            let st = unpack(one, &dest);
            assert_eq!((st.files, st.skipped), (1, 1), "{}", one.display());
            unpack(two, &dest);
            let mut links = Vec::new();
            lead_to(&dest, &mut links);
            let inside = fs::canonicalize(&dest).unwrap();
            assert!(links.iter().all(|(_, to)| to.starts_with(&inside)), "{}: {links:?}", one.display());
            assert_eq!(fs::read(dest.join("later")).unwrap(), b"x", "{}", one.display());
        }
        let _ = fs::remove_dir_all(&out);
        let _ = fs::remove_dir_all(&other);
    }

    #[test]
    fn links_round_in_a_circle_do_not_hang() {
        attack("circle", &[("one", LINK | 0o777, "two"), ("two", LINK | 0o777, "one"), ("self", LINK | 0o777, "self/x")], &|_, st, what| {
            assert_eq!(st.files + st.skipped, 3, "{what}");
        });
    }

    #[test]
    fn a_folder_that_was_there_keeps_its_permissions() {
        let out = tmp("there");
        let umask = umask(&out);
        for arch in archives(&out, &[("app/", DIR | 0o777, ""), ("app/new/", DIR | 0o750, ""), ("app/new/x.txt", FILE | 0o640, "x")]) {
            let dest = beside(&arch, "out");
            fs::create_dir_all(dest.join("app")).unwrap();
            fs::set_permissions(dest.join("app"), fs::Permissions::from_mode(0o700)).unwrap();
            unpack(&arch, &dest);
            assert_eq!(mode(&dest.join("app")), 0o700, "{}", arch.display());
            assert_eq!(mode(&dest.join("app/new")), 0o750 & !umask, "{}", arch.display());
            assert_eq!(mode(&dest.join("app/new/x.txt")), 0o640 & !umask, "{}", arch.display());
        }
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn only_links_of_the_selection_are_made_and_counted() {
        let out = tmp("selection");
        let members = [("a.txt", FILE | 0o644, "a"), ("in", LINK | 0o777, "a.txt"), ("out", LINK | 0o777, "/etc/hosts")];
        for arch in archives(&out, &members) {
            for (name, files, skipped) in [("a.txt", 1, 0), ("in", 0, 1), ("out", 0, 1)] {
                let dest = beside(&arch, name);
                let opts = Options { only: vec![name.into()], ..Default::default() };
                let st = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap();
                assert_eq!((st.files, st.skipped), (files, skipped), "{}: {name}", arch.display());
                assert_eq!(fs::read_dir(&dest).unwrap().count() as u64, files, "{}: {name}", arch.display());
            }
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// A member dragged or copied out of a folder of the archive is written to a scratch folder with its whole path, then only the member
    /// moves on: its links must not lead out of the folder it ends up in.
    /// Opening a link in an archive extracts only the link: without what it leads to, nothing would open and nothing would say so.
    #[test]
    fn a_link_selected_without_what_it_leads_to_is_left_out() {
        let out = tmp("alone");
        for arch in archives(&out, &[("d/real.txt", FILE | 0o644, "r"), ("d/link", LINK | 0o777, "real.txt")]) {
            for (tag, only, want) in [("link", vec!["d/link"], (0, 1)), ("both", vec!["d/link", "d/real.txt"], (2, 0)), ("folder", vec!["d"], (2, 0))] {
                let opts = Options { only: only.into_iter().map(String::from).collect(), ..Default::default() };
                let dest = beside(&arch, tag);
                let st = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap();
                assert_eq!((st.files, st.skipped), want, "{}: {tag}", arch.display());
                assert_eq!(fs::read(dest.join("d/link")).ok(), (want.0 == 2).then(|| b"r".to_vec()), "{}: {tag}", arch.display());
                assert_eq!(missing(dest.join("d/link")), want.0 == 0, "{}: {tag}", arch.display());
            }
        }
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn links_of_a_member_moved_out_of_its_folder_stay_inside() {
        let out = tmp("moved");
        let members = [
            ("a/b/evil/readme.txt", FILE | 0o644, "r"),
            ("a/b/evil/pictures", LINK | 0o777, "../../.ssh"),
            ("a/b/evil/round", LINK | 0o777, "../../b/evil/readme.txt"),
            ("a/b/evil/in", LINK | 0o777, "readme.txt"),
            ("a/b/evil/beside", LINK | 0o777, "../next.txt"),
            ("a/b/next.txt", FILE | 0o644, "n"),
        ];
        for arch in archives(&out, &members) {
            let (scratch, home, what) = (beside(&arch, "scratch"), beside(&arch, "home"), arch.display());
            fs::create_dir_all(home.join(".ssh")).unwrap();
            fs::create_dir_all(home.join("Desktop")).unwrap();
            fs::write(home.join(".ssh/key"), b"key").unwrap();
            let opts = Options { only: vec!["a/b/evil".into()], ..Default::default() };
            let st = extract_with(&arch, &scratch, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!((st.files, st.skipped), (3, 2), "{what}");
            let evil = home.join("Desktop/evil");
            fs::rename(scratch.join("a/b/evil"), &evil).unwrap();
            assert!(fs::read(evil.join("pictures/key")).is_err(), "{what}: a link leads out of the Desktop");
            assert!(missing(evil.join("pictures")) && missing(evil.join("round")), "{what}");
            assert_eq!(fs::read(evil.join("in")).unwrap(), b"r", "{what}");
            assert_eq!(fs::read_link(evil.join("beside")).unwrap(), Path::new("../next.txt"), "{what}");
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// A folder that already has links of its own: what comes out of an archive must not get out through them.
    #[test]
    fn a_link_that_was_there_does_not_lead_moved_ones_outside() {
        let out = tmp("moved");
        let away = out.join("away");
        fs::create_dir_all(&away).unwrap();
        fs::write(away.join("s.txt"), "secret").unwrap();
        // the user's own links stay, wherever they lead
        let folder = |name: &str| {
            let d = out.join(name);
            fs::create_dir_all(d.join("p")).unwrap();
            symlink(&away, d.join("own")).unwrap();
            symlink(&away, d.join("p/own")).unwrap();
            d
        };
        let members = [
            ("p/deep", LINK | 0o755, "own/s.txt"),
            ("p/up", LINK | 0o755, "../own/s.txt"),
            ("p/ok", LINK | 0o755, "f.txt"),
            ("p/gone", LINK | 0o755, "nothing"),
            ("p/f.txt", FILE | 0o644, "f"),
            ("top", LINK | 0o755, "own/s.txt"),
            ("fine", LINK | 0o755, "p/f.txt"),
        ];
        let check = |d: &Path, p: &str| {
            for name in ["own".to_string(), "p/own".into()] {
                assert_eq!(fs::read_link(d.join(&name)).unwrap(), away, "{}: {name}", d.display());
            }
            for name in [format!("{p}/deep"), format!("{p}/up"), "top".into()] {
                let there = fs::symlink_metadata(d.join(&name)).is_ok();
                // (in a folder of its own, `own` is not the user's: the link leads to nothing)
                assert!(!there || p != "p" && name.ends_with("/deep"), "{}: {name}", d.display());
            }
            for (name, to) in [(format!("{p}/ok"), "f.txt"), (format!("{p}/gone"), "nothing"), ("fine".into(), "p/f.txt")] {
                assert_eq!(fs::read_link(d.join(&name)).unwrap(), Path::new(to), "{}: {name}", d.display());
            }
        };
        // a tar next to it: unpacked aside, then moved in, and its folder goes into the one with the same name
        let tar = out.join("a.tar");
        make_tar(&tar, &members);
        let d = folder("tar");
        let mut keep = |found: &[crate::Clash]| Some(vec![crate::Taken::KeepBoth; found.len()]);
        let (st, _) = crate::extract_asking(&tar, &d, crate::Place::Folder, &Options::default(), &mut keep, &mut |_| {}, &|| false).unwrap();
        check(&d, "p");
        assert_eq!((st.files, st.skipped), (4, 3));
        // copied out of the archive by the app: extracted elsewhere, then put into the folder under a free name
        let (d, aside) = (folder("copied"), out.join("aside"));
        unpack(&tar, &aside);
        let items = [("p", "p 2"), ("top", "top"), ("fine", "fine")].map(|(from, to)| {
            fs::rename(aside.join(from), d.join(to)).unwrap();
            d.join(to)
        });
        assert_eq!(super::recheck_links(&d, &items), 2);
        check(&d, "p 2");
        let _ = fs::remove_dir_all(&out);
    }

    /// What in `dir` carries a download's mark with the value of `MARK`, as macOS' own tool sees it (a link itself, not what it leads to).
    #[cfg(target_os = "macos")]
    fn marked(dir: &Path) -> std::collections::BTreeSet<String> {
        let o = std::process::Command::new("/usr/bin/xattr").args(["-r", "-s", "-p", "com.apple.quarantine"]).arg(dir).output().unwrap();
        let all = String::from_utf8(o.stdout).unwrap();
        let here = format!("{}/", dir.display());
        all.lines().filter_map(|l| l.strip_suffix(&format!(": {MARK}"))?.strip_prefix(&here)).map(str::to_string).collect()
    }

    #[cfg(target_os = "macos")]
    const MARK: &str = "0081;00000000;Safari;";

    #[cfg(target_os = "macos")]
    fn mark(p: &Path) {
        assert!(std::process::Command::new("/usr/bin/xattr").args(["-w", "com.apple.quarantine", MARK]).arg(p).status().unwrap().success());
    }

    /// Everything a marked archive brings is marked, and nothing that was in the destination before.
    #[cfg(target_os = "macos")]
    #[test]
    fn what_comes_out_of_a_marked_archive_is_marked() {
        let out = tmp("marked");
        let umask = umask(&out);
        let big = "b".repeat(parwrite::SMALL as usize + 1);
        let members = [
            ("app/", DIR | 0o755, ""),
            ("app/run", FILE | 0o755, "#!/bin/sh\n"),
            ("app/made/on/the/way.txt", FILE | 0o644, "w"),
            ("app/big.bin", FILE | 0o755, big.as_str()),
            ("app/mine.txt", FILE | 0o644, "theirs"),
            ("app/link", LINK | 0o777, "run"),
        ];
        let mut all = archives(&out, &members);
        // one file alone, through the writer the streams and the zip crate use
        let gz = out.join("one.txt.gz");
        let mut e = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
        e.write_all(b"one").unwrap();
        e.finish().unwrap();
        all.push(gz);
        for arch in all {
            let one = arch.extension().unwrap() == "gz";
            let want: Vec<&str> = if one {
                vec!["one.txt"]
            } else {
                vec!["app/big.bin", "app/link", "app/made", "app/made/on", "app/made/on/the", "app/made/on/the/way.txt", "app/mine (2).txt", "app/run"]
            };
            for is_marked in [false, true] {
                let dest = beside(&arch, if is_marked { "marked" } else { "plain" });
                fs::create_dir_all(dest.join("app")).unwrap();
                fs::write(dest.join("app/mine.txt"), b"mine").unwrap();
                if is_marked {
                    mark(&arch);
                }
                unpack(&arch, &dest);
                let want = if is_marked { want.clone() } else { Vec::new() };
                assert_eq!(marked(&dest), want.into_iter().map(str::to_string).collect(), "{}, marked: {is_marked}", arch.display());
                if !one {
                    assert_eq!(mode(&dest.join("app/run")) & 0o111, 0o111 & !umask, "{}", arch.display());
                }
            }
            // a folder the extraction makes is marked too: it can be the app itself (`Some.app.zip` with `Contents/` at its top)
            let new = beside(&arch, "new/Some.app");
            unpack(&arch, &new);
            assert!(marked(new.parent().unwrap()).contains("Some.app"), "{}", arch.display());
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// Where the mark can't be set, a program must not stay ready to run without it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_program_that_cannot_be_marked_cannot_run() {
        let out = tmp("unmarkable");
        let big = "b".repeat(parwrite::SMALL as usize + 1);
        for arch in archives(&out, &[("run", FILE | 0o755, "#!/bin/sh\n"), ("big", FILE | 0o755, big.as_str()), ("a.txt", FILE | 0o644, "a")]) {
            for is_marked in [false, true] {
                if is_marked {
                    mark(&arch);
                }
                let dest = beside(&arch, if is_marked { "marked" } else { "plain" });
                fs::create_dir(&dest).unwrap();
                let deny = "everyone deny writeextattr,file_inherit,directory_inherit";
                assert!(std::process::Command::new("/bin/chmod").args(["+a", deny]).arg(&dest).status().unwrap().success());
                unpack(&arch, &dest);
                assert!(marked(&dest).is_empty(), "{}", arch.display());
                assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"a", "{}", arch.display());
                for name in ["run", "big"] {
                    assert_eq!(mode(&dest.join(name)) & 0o111 != 0, !is_marked, "{}: {name}, marked: {is_marked}", arch.display());
                }
            }
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// A file added to a downloaded archive does not make the rest of it safe.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_marked_archive_stays_marked_when_it_is_changed() {
        let out = tmp("edited");
        for arch in archives(&out, &[("run", FILE | 0o755, "#!/bin/sh\n"), ("a.txt", FILE | 0o644, "a")]).into_iter().filter(|a| crate::is_editable(a)) {
            mark(&arch);
            crate::rename(&arch, "a.txt", "b.txt", &Options::default(), &mut |_| {}, &|| false).unwrap();
            let dest = beside(&arch, "out");
            unpack(&arch, &dest);
            assert_eq!(marked(&dest), ["b.txt", "run"].map(str::to_string).into(), "{}", arch.display());
        }
        let _ = fs::remove_dir_all(&out);
    }
}
