//! Archive into archive (the converter's step 1e): the members go from the source's reader straight into the new archive's writer.
//! ISO, a single `.gz` or `.xz` file and archives only the `zip` or `sevenz-rust2` crate reads still go through a folder.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, anyhow};

use super::{
    CHUNK, Cancelled, CompressCtx, CompressOptions, Converted, Format, Kind, Options, Part, PasswordError, Progress, SOLID_BLOCK, claim_path, compress_with, create_part,
    extract, is_tar, kind_of, links, names, open_stream, own, own_archive, sanitize, source_len, split_name, sz_content_methods_mt, tar_mtime,
    zipwrite, zstd_encoder,
};

/// One member as the new archive gets it: its name made safe as an extraction makes it, `/` between the parts.
pub(crate) struct Member {
    pub(crate) name: String,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) mtime: Option<SystemTime>,
    /// Its Unix permissions, when the source has them (never on Windows, as for an extraction).
    pub(crate) mode: Option<u32>,
    /// A symbolic link: its data is what it points to.
    pub(crate) link: bool,
}

impl Member {
    /// The Unix mode as a ZIP and a 7z store it, with the kind of the member; 0 when the source has none.
    pub(crate) fn unix_mode(&self) -> u32 {
        if self.link {
            return 0o120777;
        }
        self.mode.map_or(0, |m| m & 0o777 | if self.is_dir { 0o040000 } else { 0o100000 })
    }
}

/// A member on its way to the writer: a tar's own, or one of the list built before anything was written, shared with a 7z's writer.
pub(crate) enum MemberRef {
    Own(Member),
    Shared(Arc<Member>),
}

impl std::ops::Deref for MemberRef {
    type Target = Member;
    fn deref(&self) -> &Member {
        match self {
            MemberRef::Own(m) => m,
            MemberRef::Shared(m) => m,
        }
    }
}

enum Msg {
    Member(MemberRef),
    Data(Vec<u8>),
    End,
}

/// Chunks on their way from the source to the writer at most (of [`CHUNK`] bytes each).
const AHEAD: usize = 64;

/// A file of a tar with second names is read into memory for all of them up to this size.
const HELD: u64 = 4 << 20;

pub(crate) fn convert(
    archive: &Path,
    format: Format,
    level: u32,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<Converted> {
    let Some(src) = Source::open(archive)? else {
        return through_folder(archive, format, level, progress, cancelled);
    };
    let level = level.min(9);
    let dir = archive.parent().unwrap_or(Path::new("."));
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, _) = split_name(&name);
    let stem = if stem.is_empty() { "Arşiv" } else { stem };
    let requested = dir.join(format!("{stem}.{}", format.extension()));
    let (dest, _writing) = claim_path(&requested, false);
    let part_path = crate::part_path(&dest);
    // listed first, so names are checked before anything is written; a 7z needs the list too (a tar is read twice for it).
    // The source thread is handed the members built here, so it does not build them (and a RAR's copies) a second time.
    let (list, total, base, plan) = match &src {
        Source::Own(a, rar) => {
            let names = names::Names::of(a);
            let members = a.entries().iter().map(|e| own_member(&names, e, *rar).map(|m| m.map(Arc::new))).collect::<Result<Vec<_>>>()?;
            let copies = own_copies(&names, a.entries(), *rar)?;
            let total = members.iter().flatten().map(|m| m.size).chain(copies.iter().map(|(_, m)| m.size)).fold(0u64, u64::saturating_add);
            // only a 7z's writer needs the members as one list (their data comes last, in the same order: [`CopySink`]);
            // it shares the members the source sends, rather than either side building its own
            let list = if format == Format::SevenZ {
                members.iter().flatten().cloned().chain(turns(copies.clone(), |m| m.size).into_iter().flatten().flat_map(|(_, names)| names)).collect()
            } else {
                Vec::new()
            };
            (list, total, 0, Some(OwnPlan { members, copies }))
        }
        Source::Tar(kind) if format == Format::SevenZ => {
            let len = source_len(archive)?;
            (tar_list(*kind, archive, len * 2, progress, cancelled)?, len * 2, len, None)
        }
        Source::Tar(_) => (Vec::new(), source_len(archive)?, 0, None),
    };
    let file = create_part(&part_path).with_context(|| crate::tr::tr("Oluşturulamadı: {path}").replace("{path}", &part_path.display().to_string()))?;
    let mut part = Part::One(file, part_path.clone());
    let (packed, stop) = (AtomicU64::new(0), AtomicBool::new(false));
    let (tx, rx) = sync_channel::<Msg>(AHEAD);
    let mut s = Stream {
        rx: Some(rx),
        chunk: Vec::new(),
        at: 0,
        left: 0,
        ended: true,
        name: String::new(),
        progress,
        cancelled,
        base,
        done: 0,
        total,
        packed: matches!(src, Source::Tar(_)).then_some(&packed),
        last_emit: 0,
        was_cancelled: false,
        error: None,
    };
    let mut quiet = |_: Progress| {};
    let mut ctx = CompressCtx { progress: &mut quiet, cancelled, done: 0, total: 0, last_emit: 0, was_cancelled: false, current: String::new() };
    let (src, packed, stop) = (&src, &packed, &stop);
    let res = std::thread::scope(|sc| {
        let source = sc.spawn(move || src.send(archive, tx, packed, stop, plan));
        let written = match format {
            Format::Zip => zipwrite::write_stream(&mut s, &mut part, level, &mut ctx),
            Format::SevenZ => write_7z(&list, &mut s, &mut part, level),
            Format::TarZst | Format::Tar | Format::TarGz => write_tar(format, &mut s, &mut part, level),
        };
        // a writer that stopped early lets the source stop too
        s.rx = None;
        stop.store(true, Ordering::Relaxed);
        let sent = source.join().unwrap_or_else(|_| Err(anyhow!(crate::tr::tr("Arşiv girdisi okunamadı: {name}").replace("{name}", &s.name))));
        match (written, sent) {
            (Ok(()), Ok(links_left_out)) => Ok(links_left_out),
            // the source's own failure first: the writer's is what it caused
            (_, Err(e)) => Err(e),
            (Err(e), Ok(_)) => Err(s.error.take().unwrap_or(e)),
        }
    });
    drop(part);
    let res = res.and_then(|links_left_out| {
        let path = crate::rename_free(&part_path, &requested, true)
            .with_context(|| crate::tr::tr("Arşiv kaydedilemedi: {path}").replace("{path}", &dest.display().to_string()))?;
        Ok(Converted { path, links_left_out })
    });
    match res {
        Ok(made) => {
            s.done = s.total.saturating_sub(s.base);
            s.packed = None;
            s.emit(true);
            Ok(made)
        }
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            if s.was_cancelled || ctx.was_cancelled || cancelled() { Err(Cancelled.into()) } else { Err(e) }
        }
    }
}

/// For what does not stream: unpacked into a hidden folder next to the archive, packed again, the folder removed however it ends.
fn through_folder(
    archive: &Path,
    format: Format,
    level: u32,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<Converted> {
    struct Gone(PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir = archive.parent().unwrap_or(Path::new("."));
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let work = Gone(dir.join(format!(".rf-convert-{}-{stamp}", std::process::id())));
    let mut half = |p: Progress, second: bool| {
        let total = p.total_bytes.max(1);
        progress(Progress { done_bytes: if second { total + p.done_bytes } else { p.done_bytes }, total_bytes: total * 2, current: p.current });
    };
    let links_left_out = extract(archive, &work.0, &mut |p| half(p, false), cancelled)?.skipped;
    let sources: Vec<PathBuf> = fs::read_dir(&work.0)?.map(|e| e.map(|e| e.path())).collect::<std::io::Result<_>>()?;
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, _) = split_name(&name);
    let stem = if stem.is_empty() { "Arşiv" } else { stem };
    let dest = dir.join(format!("{stem}.{}", format.extension()));
    let made = compress_with(&sources, &dest, format, level, &CompressOptions::default(), &mut |p| half(p, true), cancelled)?;
    Ok(Converted { path: made.path, links_left_out })
}

/// An archive our own reader reads, listed before anything is written: each entry's member (`None` for one left out),
/// and a RAR's copies. Handed to the source thread, which sends these instead of building them again.
struct OwnPlan {
    members: Vec<Option<Arc<Member>>>,
    copies: Vec<(usize, Arc<Member>)>,
}

/// What the members are read from.
enum Source {
    /// ZIP, 7z or RAR (`true`) through our own reader: decoded in order, every checksum verified.
    Own(rarchive::Archive, bool),
    Tar(Kind),
}

impl Source {
    /// `None` when only the folder way reads the archive.
    fn open(archive: &Path) -> Result<Option<Source>> {
        let kind = kind_of(archive).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &archive.display().to_string()))?;
        match kind {
            Kind::Zip | Kind::SevenZ | Kind::Rar => {
                let Some(a) = own_archive(archive, &Options::default())? else { return Ok(None) };
                // no password is ever given here: such an archive fails as its extraction does, before anything is written
                if a.needs_password() {
                    return Err(PasswordError::Required.into());
                }
                Ok(Some(Source::Own(a, kind == Kind::Rar)))
            }
            k if is_tar(k) => Ok(Some(Source::Tar(k))),
            _ => Ok(None),
        }
    }

    /// Sends the members and their data in order, until the end or until the writer is gone (it says so with `stop` too). The number of
    /// links that could not be sent.
    fn send(&self, archive: &Path, tx: SyncSender<Msg>, packed: &AtomicU64, stop: &AtomicBool, plan: Option<OwnPlan>) -> Result<u64> {
        match self {
            Source::Own(a, _) => {
                let plan = plan.expect("an archive our own reader reads was listed first");
                let mut sink = ChanSink { tx, entries: a.entries(), members: plan.members, left_out: 0, buf: Vec::new(), open: false, gone: false };
                let r = a.extract(&mut sink);
                if sink.gone {
                    return Ok(0);
                }
                r.map_err(own::map_err)?;
                let same = plan.copies;
                let left_out = sink.left_out - same.len() as u64;
                for left in turns(same, |m| m.size) {
                    let mut again = CopySink { out: &mut sink, entries: a.entries(), left, now: Vec::new(), held: Vec::new(), stop, done: false };
                    let r = a.extract(&mut again);
                    let done = again.done;
                    if sink.gone {
                        return Ok(0);
                    }
                    if !done {
                        r.map_err(own::map_err)?;
                    }
                }
                Ok(left_out)
            }
            Source::Tar(kind) => {
                let gone = Cell::new(false);
                let put = |m: Msg| {
                    tx.send(m).map_err(|_| {
                        gone.set(true);
                        anyhow!("gone")
                    })
                };
                let mut each = |m: Member, data: &mut dyn Read, read: &Cell<u64>| {
                    let is_dir = m.is_dir;
                    put(Msg::Member(MemberRef::Own(m)))?;
                    while !is_dir {
                        let mut chunk = Vec::with_capacity(CHUNK);
                        let n = (&mut *data).take(CHUNK as u64).read_to_end(&mut chunk).context(crate::tr::tr("Tar girdisi okunamadı"))?;
                        // (a tar read again starts from 0: the bar does not go back)
                        packed.fetch_max(read.get(), Ordering::Relaxed);
                        if n == 0 {
                            break;
                        }
                        put(Msg::Data(chunk))?;
                    }
                    put(Msg::End)
                };
                let r = tar_walk(*kind, archive, &mut each).and_then(|linked| {
                    tar_again(*kind, archive, turns(linked.same, |m| m.size), stop, &mut each)?;
                    Ok(linked.left_out)
                });
                if gone.get() { Ok(0) } else { r }
            }
        }
    }
}

/// A rarchive member as the new archive gets it; `None` for the archive's root and for a link that does not say what it points to.
fn own_member(names: &names::Names, e: &rarchive::Entry, rar: bool) -> Result<Option<Member>> {
    let Some(rel) = sanitize(&names.of_entry(e))? else { return Ok(None) };
    let attributes = if rar { links::attributes_of_rar(e) } else { e.attributes };
    if e.is_link && !(links::is_link(attributes) && links::fits(e.size)) {
        return Ok(None);
    }
    let is_dir = e.is_dir && !e.is_link;
    Ok(Some(Member { name: path_name(&rel), is_dir, size: if is_dir { 0 } else { e.size }, mtime: own::mtime(e), mode: links::mode_of(e.attributes), link: e.is_link }))
}

/// The files a RAR 5 stores as "the same as that one" ([`own::Copies`]), each with the place of the member that has its content.
///
/// WHY (issue #8555): the reader hands them over as links that say nothing, so they were left out here, though an extraction writes them.
fn own_copies(names: &names::Names, entries: &[rarchive::Entry], rar: bool) -> Result<Vec<(usize, Arc<Member>)>> {
    if !rar {
        return Ok(Vec::new());
    }
    let mut places: Vec<(usize, usize)> = own::Copies::of(entries).source.into_iter().collect();
    places.sort_unstable();
    let mut same = Vec::with_capacity(places.len());
    for (copy, source) in places {
        let e = &entries[copy];
        let Some(rel) = sanitize(&names.of_entry(e))? else { continue };
        let m = Member { name: path_name(&rel), is_dir: false, size: entries[source].size, mtime: own::mtime(e), mode: links::mode_of(links::attributes_of_rar(&entries[source])), link: false };
        same.push((source, Arc::new(m)));
    }
    Ok(same)
}

/// The name the new archive stores for a path `sanitize` made.
fn path_name(rel: &Path) -> String {
    rel.iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join("/")
}

/// Hands what rarchive decodes to the channel, in chunks of [`CHUNK`].
struct ChanSink<'a> {
    tx: SyncSender<Msg>,
    entries: &'a [rarchive::Entry],
    /// The members built before anything was written, by their entry's place in the archive.
    members: Vec<Option<Arc<Member>>>,
    /// Links that say nowhere what they point to.
    left_out: u64,
    buf: Vec<u8>,
    /// A member was sent and its end is still to come.
    open: bool,
    gone: bool,
}

impl ChanSink<'_> {
    fn put(&mut self, m: Msg) -> io::Result<()> {
        self.tx.send(m).map_err(|_| {
            self.gone = true;
            io::Error::other("gone")
        })
    }
}

impl rarchive::Sink for ChanSink<'_> {
    fn begin(&mut self, e: &rarchive::Entry) -> io::Result<bool> {
        let Some(m) = self.entries.element_offset(e).and_then(|i| self.members.get_mut(i).and_then(Option::take)) else {
            self.left_out += u64::from(e.is_link);
            return Ok(false);
        };
        self.put(Msg::Member(MemberRef::Shared(m)))?;
        self.open = true;
        Ok(true)
    }

    fn data(&mut self, b: &[u8]) -> io::Result<()> {
        self.buf.extend_from_slice(b);
        if self.buf.len() >= CHUNK {
            let full = std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK));
            self.put(Msg::Data(full))?;
        }
        Ok(())
    }

    fn end(&mut self, _: &rarchive::Entry) -> io::Result<()> {
        if !std::mem::take(&mut self.open) {
            return Ok(());
        }
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.put(Msg::Data(rest))?;
        }
        self.put(Msg::End)
    }
}

/// Reads a RAR again for the files in it that are the same as another one ([`own_copies`]): their content goes to `out` under their names.
struct CopySink<'a, 'b> {
    out: &'a mut ChanSink<'b>,
    entries: &'b [rarchive::Entry],
    /// The members still to come whose content is wanted, by their place in the archive, and the names it goes under.
    left: BTreeMap<usize, Vec<Arc<Member>>>,
    /// The names for the member being read, and its data when they are several.
    now: Vec<Arc<Member>>,
    held: Vec<u8>,
    stop: &'a AtomicBool,
    /// Nothing is left to read, so the reader was told to stop.
    done: bool,
}

impl rarchive::Sink for CopySink<'_, '_> {
    fn begin(&mut self, e: &rarchive::Entry) -> io::Result<bool> {
        self.done = self.left.is_empty();
        self.out.gone |= self.stop.load(Ordering::Relaxed);
        if self.done || self.out.gone {
            return Err(io::Error::other("stopped"));
        }
        let Some(names) = self.entries.element_offset(e).and_then(|i| self.left.remove(&i)) else { return Ok(false) };
        self.now = names;
        if self.now.len() == 1 {
            self.out.put(Msg::Member(MemberRef::Shared(self.now.remove(0))))?;
            self.out.open = true;
        }
        Ok(true)
    }

    fn data(&mut self, b: &[u8]) -> io::Result<()> {
        if self.now.is_empty() {
            return self.out.data(b);
        }
        self.held.extend_from_slice(b);
        Ok(())
    }

    fn end(&mut self, e: &rarchive::Entry) -> io::Result<()> {
        for m in std::mem::take(&mut self.now) {
            self.out.put(Msg::Member(MemberRef::Shared(m)))?;
            for chunk in self.held.chunks(CHUNK) {
                self.out.put(Msg::Data(chunk.to_vec()))?;
            }
            self.out.put(Msg::End)?;
        }
        self.held.clear();
        self.out.end(e)
    }
}

/// What a tar has besides its folders, files and symbolic links.
#[derive(Default)]
struct Linked {
    /// The second names of its files (hard links), each with the place in the tar of the file it is a name of.
    same: Vec<(usize, Member)>,
    /// Links that lead to nothing in the tar, or do not say where they lead.
    left_out: u64,
}

/// A tar's folders, files and symbolic links in order (their names checked as an extraction does), with the compressed bytes read.
///
/// tar packs a file with two names once, and the second name only says so. Its data may be far behind by then, or still to come, so
/// these names are given back, for [`tar_again`]. They were left out here without a word: the new archive had fewer files.
fn tar_walk(kind: Kind, archive: &Path, each: &mut dyn FnMut(Member, &mut dyn Read, &Cell<u64>) -> Result<()>) -> Result<Linked> {
    let read = std::rc::Rc::new(Cell::new(0u64));
    let mut ar = tar::Archive::new(open_stream(kind, archive, read.clone())?);
    let mut names = names::TarNames::default();
    let mut linked = Linked::default();
    // the files so far, with their second names: the place in the tar and the size
    let mut there: HashMap<String, (usize, u64)> = HashMap::new();
    let mut early: Vec<(String, Member)> = Vec::new();
    for (at, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
        let mut e = e.and_then(crate::holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
        let name = names.name(&e.path_bytes());
        let t = e.header().entry_type();
        let file = t.is_file() || t.is_contiguous() || t.is_gnu_sparse();
        if !(file || t.is_dir() || t.is_symlink() || t.is_hard_link()) {
            continue;
        }
        let Some(rel) = sanitize(&name)? else { continue };
        let mtime = e.header().mtime().ok().and_then(tar_mtime);
        let mode = e.header().mode().ok().filter(|_| cfg!(not(windows)));
        let mut m = Member { name: path_name(&rel), is_dir: t.is_dir(), size: 0, mtime, mode, link: t.is_symlink() };
        if t.is_symlink() {
            let to = e.link_name_bytes().unwrap_or_default().into_owned();
            m.size = to.len() as u64;
            if links::fits(m.size) {
                each(m, &mut &to[..], &read)?;
            } else {
                linked.left_out += 1;
            }
        } else if t.is_hard_link() {
            // (its target is the name of a file of the archive, not a path from where it is)
            let Some(of) = e.link_name_bytes().and_then(|to| sanitize(&names.known(&to)).ok().flatten()) else {
                linked.left_out += 1;
                continue;
            };
            let of = path_name(&of);
            match there.get(&of).copied() {
                // (what `tar -c a a` writes for the second one)
                Some(_) if of == m.name => {}
                Some((at, size)) => {
                    m.size = size;
                    there.insert(m.name.clone(), (at, size));
                    linked.same.push((at, m));
                }
                None => early.push((of, m)),
            }
        } else {
            if file {
                m.size = e.size();
                there.insert(m.name.clone(), (at, m.size));
            }
            each(m, &mut e, &read)?;
        }
    }
    for (of, mut m) in early {
        match there.get(&of).copied() {
            Some((at, size)) => {
                m.size = size;
                there.insert(m.name.clone(), (at, size));
                linked.same.push((at, m));
            }
            None => linked.left_out += 1,
        }
    }
    Ok(linked)
}

/// The order the second names go into the new archive: for each time the tar is read again, the places of the files and their names.
/// A small file gets all of its names at once, a big one ([`HELD`]) one name each time.
fn turns<T>(same: Vec<(usize, T)>, size: impl Fn(&T) -> u64) -> Vec<BTreeMap<usize, Vec<T>>> {
    let mut turns: Vec<BTreeMap<usize, Vec<T>>> = Vec::new();
    let mut had: HashMap<usize, usize> = HashMap::new();
    for (at, m) in same {
        let mut turn = 0;
        if size(&m) > HELD {
            let n = had.entry(at).or_default();
            (turn, *n) = (*n, *n + 1);
        }
        if turns.len() <= turn {
            turns.push(BTreeMap::new());
        }
        turns[turn].entry(at).or_default().push(m);
    }
    turns
}

/// Reads the tar again for the second names of its files, each with the whole content, as an extraction makes them.
fn tar_again(
    kind: Kind,
    archive: &Path,
    turns: Vec<BTreeMap<usize, Vec<Member>>>,
    stop: &AtomicBool,
    each: &mut dyn FnMut(Member, &mut dyn Read, &Cell<u64>) -> Result<()>,
) -> Result<()> {
    let mut skipped = vec![0u8; if turns.is_empty() { 0 } else { CHUNK }];
    for turn in turns {
        let mut turn = turn.into_iter().peekable();
        let read = std::rc::Rc::new(Cell::new(0u64));
        let mut ar = tar::Archive::new(open_stream(kind, archive, read.clone())?);
        for (at, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
            if turn.peek().is_none() {
                break;
            }
            let mut e = e.context(crate::tr::tr("Tar girdisi okunamadı"))?;
            let Some((_, mut names)) = turn.next_if(|(of, _)| *of == at) else {
                // read here (not skipped by the tar reader), so that a cancel is seen inside a big member too
                while !stop.load(Ordering::Relaxed) && e.read(&mut skipped).context(crate::tr::tr("Tar girdisi okunamadı"))? > 0 {}
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                continue;
            };
            let mut e = crate::holes::Entry::new(e).context(crate::tr::tr("Tar girdisi okunamadı"))?;
            if names.len() == 1 {
                each(names.remove(0), &mut e, &read)?;
                continue;
            }
            let mut data = Vec::new();
            e.read_to_end(&mut data).context(crate::tr::tr("Tar girdisi okunamadı"))?;
            for m in names {
                each(m, &mut &data[..], &read)?;
            }
        }
        if let Some((_, names)) = turn.next() {
            // (the tar was changed meanwhile)
            return Err(anyhow!(crate::tr::tr("Arşiv girdisi okunamadı: {name}").replace("{name}", &names[0].name)));
        }
    }
    Ok(())
}

/// A tar's members, for a 7z: the first half of the progress, `total` being both halves.
fn tar_list(kind: Kind, archive: &Path, total: u64, progress: &mut dyn FnMut(Progress), cancelled: &dyn Fn() -> bool) -> Result<Vec<Arc<Member>>> {
    let mut list = Vec::new();
    let mut buf = vec![0u8; CHUNK];
    let mut last = 0u64;
    let linked = tar_walk(kind, archive, &mut |m, data, read| {
        // read through the data here (not skipped by the tar reader), so that a cancel is seen inside a big member too
        loop {
            if cancelled() {
                return Err(Cancelled.into());
            }
            if read.get().saturating_sub(last) >= 128 * 1024 {
                last = read.get();
                progress(Progress { done_bytes: last, total_bytes: total, current: m.name.clone() });
            }
            if data.read(&mut buf).context(crate::tr::tr("Tar girdisi okunamadı"))? == 0 {
                break;
            }
        }
        list.push(Arc::new(m));
        Ok(())
    })?;
    // (their data comes last, in the same order: `tar_again`)
    list.extend(turns(linked.same, |m| m.size).into_iter().flatten().flat_map(|(_, names)| names).map(Arc::new));
    Ok(list)
}

/// The writer's end of the channel: the members in order, each one's data through `Read`, exactly as long as the member said.
pub(crate) struct Stream<'a> {
    rx: Option<Receiver<Msg>>,
    chunk: Vec<u8>,
    at: usize,
    /// Data of the current member still to come, and whether its end was seen.
    left: u64,
    ended: bool,
    name: String,
    progress: &'a mut dyn FnMut(Progress),
    cancelled: &'a dyn Fn() -> bool,
    /// Progress: `base` plus the bytes read here, or plus the compressed bytes the source has read (`packed`, a tar).
    base: u64,
    done: u64,
    total: u64,
    packed: Option<&'a AtomicU64>,
    last_emit: u64,
    was_cancelled: bool,
    /// What went wrong on this side (a member of another length than it said).
    error: Option<anyhow::Error>,
}

impl Stream<'_> {
    /// The next member, past whatever of the current one was not read.
    pub(crate) fn next_member(&mut self) -> Result<Option<MemberRef>> {
        let mut skip = vec![0u8; if self.left > 0 { CHUNK } else { 0 }];
        while self.left > 0 || !self.ended {
            if self.read(&mut skip)? == 0 && self.left > 0 {
                return Err(self.fail().into());
            }
        }
        match self.recv()? {
            None => Ok(None),
            Some(Msg::Member(m)) => {
                self.name.clone_from(&m.name);
                (self.left, self.ended) = (m.size, false);
                self.emit(false);
                Ok(Some(m))
            }
            Some(_) => Err(self.fail().into()),
        }
    }

    fn recv(&mut self) -> io::Result<Option<Msg>> {
        loop {
            let Some(rx) = &self.rx else { return Ok(None) };
            match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(m) => return Ok(Some(m)),
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
                Err(RecvTimeoutError::Timeout) => {
                    if (self.cancelled)() {
                        self.was_cancelled = true;
                        return Err(io::Error::other("iptal"));
                    }
                    self.emit(false);
                }
            }
        }
    }

    /// The current member's data does not add up: the source's error, if it has one, is what the user sees.
    fn fail(&mut self) -> io::Error {
        let e = anyhow!(crate::tr::tr("Arşiv girdisi okunamadı: {name}").replace("{name}", &self.name));
        let text = e.to_string();
        self.error.get_or_insert(e);
        io::Error::other(text)
    }

    fn emit(&mut self, force: bool) {
        let done = self.base + self.packed.map_or(self.done, |p| p.load(Ordering::Relaxed));
        if force || done.saturating_sub(self.last_emit) >= 128 * 1024 {
            self.last_emit = done;
            (self.progress)(Progress { done_bytes: done.min(self.total), total_bytes: self.total, current: self.name.clone() });
        }
    }
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            self.was_cancelled = true;
            return Err(io::Error::other("iptal"));
        }
        if self.left == 0 {
            if !self.ended {
                match self.recv()? {
                    Some(Msg::End) => self.ended = true,
                    _ => return Err(self.fail()),
                }
            }
            return Ok(0);
        }
        while self.at >= self.chunk.len() {
            match self.recv()? {
                Some(Msg::Data(d)) if d.len() as u64 <= self.left => (self.chunk, self.at) = (d, 0),
                _ => return Err(self.fail()),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        self.left -= n as u64;
        self.done += n as u64;
        self.emit(false);
        Ok(n)
    }
}

/// tar, tar.gz or tar.zst, with the headers `compress` writes for files and folders on disk.
fn write_tar(format: Format, s: &mut Stream, part: &mut Part, level: u32) -> Result<()> {
    let out = BufWriter::with_capacity(CHUNK, part);
    match format {
        Format::TarZst => tar_members(zstd_encoder(out, level)?, s)?.finish()?.flush()?,
        Format::TarGz => tar_members(crate::pardeflate::ParGz::new(out, level)?, s)?.finish()?.flush()?,
        _ => tar_members(out, s)?.flush()?,
    }
    Ok(())
}

fn tar_members<W: Write>(w: W, s: &mut Stream) -> Result<W> {
    let mut tb = tar::Builder::new(w);
    while let Some(m) = s.next_member()? {
        let mut h = tar::Header::new_gnu();
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(m.mtime.unwrap_or_else(SystemTime::now).duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        if m.is_dir {
            h.set_mode(m.mode.map_or(0o755, |m| m & 0o777));
            h.set_entry_type(tar::EntryType::Directory);
            h.set_size(0);
            tb.append_data(&mut h, format!("{}/", m.name), io::empty())?;
        } else if m.link {
            let mut to = Vec::new();
            s.read_to_end(&mut to)?;
            h.set_mode(0o777);
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            crate::edit::tar_names(&mut tb, &mut h, m.name.as_bytes(), Some(&to))?;
            tb.append(&h, io::empty())?;
        } else {
            h.set_mode(m.mode.map_or(0o644, |m| m & 0o777));
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(m.size);
            tb.append_data(&mut h, &m.name, &mut *s)?;
        }
    }
    Ok(tb.into_inner()?)
}

/// 7z as `compress` writes it: folders and empty files first, the rest solid in blocks, LZMA2 on several threads.
fn write_7z(list: &[Arc<Member>], s: &mut Stream, part: &mut Part, level: u32) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, NtTime, SourceReader};
    let entry = |m: &Member| {
        let mut e = if m.is_dir { ArchiveEntry::new_directory(&m.name) } else { ArchiveEntry::new_file(&m.name) };
        if let Ok(t) = NtTime::try_from(m.mtime.unwrap_or_else(SystemTime::now)) {
            e.last_modified_date = t;
            e.has_last_modified_date = true;
        }
        // (as `compress` writes it)
        e.has_windows_attributes = true;
        e.windows_attributes = if m.is_dir { 0x10 } else { 0x20 };
        if m.mode.is_some() || m.link {
            e.windows_attributes |= (m.unix_mode() << 16) | 0x8000;
        }
        e
    };
    let mut sw = ArchiveWriter::new(part).map_err(|e| anyhow::Error::new(e).context(crate::tr::tr("7z oluşturulamadı")))?;
    sw.set_content_methods(sz_content_methods_mt(level, None, true, None));
    for m in list.iter().filter(|m| m.is_dir || m.size == 0) {
        sw.push_archive_entry::<&[u8]>(entry(m), None).map_err(|e| anyhow::Error::new(e).context("7z'ye eklenemedi"))?;
    }
    let files: Vec<&Arc<Member>> = list.iter().filter(|m| !m.is_dir && m.size > 0).collect();
    let cell = RefCell::new(&mut *s);
    let mut start = 0;
    while start < files.len() {
        let mut end = start;
        let mut bytes = 0u64;
        while end < files.len() && (end == start || bytes.saturating_add(files[end].size) <= SOLID_BLOCK) {
            bytes = bytes.saturating_add(files[end].size);
            end += 1;
        }
        let block = &files[start..end];
        let entries: Vec<ArchiveEntry> = block.iter().map(|m| entry(m)).collect();
        let readers: Vec<SourceReader<Next>> = block.iter().map(|m| SourceReader::new(Next { s: &cell, m: *m, started: false })).collect();
        sw.push_archive_entries(entries, readers).map_err(|e| anyhow::Error::new(e).context("7z'ye eklenemedi"))?;
        start = end;
    }
    // the folders and empty files after the last member with data are in already
    let mut s = cell.borrow_mut();
    while let Some(m) = s.next_member()? {
        if !m.is_dir && m.size > 0 {
            return Err(s.fail().into());
        }
    }
    sw.finish()?.flush()?;
    Ok(())
}

/// One member of a 7z solid block: the stream's next member with data, which has to be `m`.
struct Next<'a, 'b> {
    s: &'a RefCell<&'a mut Stream<'b>>,
    m: &'a Arc<Member>,
    started: bool,
}

impl Read for Next<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut s = self.s.borrow_mut();
        while !self.started {
            match s.next_member() {
                Ok(Some(m)) if !m.is_dir && m.size > 0 => {
                    if m.name != self.m.name || m.size != self.m.size {
                        return Err(s.fail());
                    }
                    self.started = true;
                }
                Ok(Some(_)) => {}
                Ok(None) => return Err(s.fail()),
                Err(e) => return Err(io::Error::other(e.to_string())),
            }
        }
        s.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cancelled, CompressOptions, PasswordError, compress, compress_with, extract, list, rar};
    use std::fs::File;
    use std::sync::atomic::AtomicU32;
    use std::time::UNIX_EPOCH;

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh folder, under the parent the crate's other tests use (they sweep what a run leaves there).
    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join("rf-archive-tests").join(format!("convert-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// `base/proje`: nested, empty and Turkish-named folders, an empty file, one bigger than a chunk; times in even seconds (ZIP).
    fn tree(base: &Path) -> PathBuf {
        let root = base.join("proje");
        fs::create_dir_all(root.join("alt/derin")).unwrap();
        fs::create_dir_all(root.join("boş klasör")).unwrap();
        let big: Vec<u8> = (0..700_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let files: [(&str, &[u8]); 5] = [
            ("a.txt", b"merhaba dunya"),
            ("büyük.bin", &big),
            ("alt/b.txt", b"ikinci"),
            ("alt/boş.dat", b""),
            ("alt/derin/çğü.txt", "çğüşiö içerik".as_bytes()),
        ];
        for (i, (name, data)) in files.iter().enumerate() {
            let p = root.join(name);
            fs::write(&p, data).unwrap();
            let t = UNIX_EPOCH + Duration::from_secs(1_600_000_000 + 86_402 * i as u64);
            File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        root
    }

    /// Everything under `root`: relative name -> (folder?, bytes, modified).
    fn snapshot(root: &Path) -> BTreeMap<String, (bool, Vec<u8>, SystemTime)> {
        fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, (bool, Vec<u8>, SystemTime)>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let name = format!("{prefix}{}", e.file_name().to_string_lossy());
                let m = e.metadata().unwrap();
                if m.is_dir() {
                    out.insert(name.clone(), (true, Vec::new(), m.modified().unwrap()));
                    walk(&e.path(), &format!("{name}/"), out);
                } else {
                    out.insert(name, (false, fs::read(e.path()).unwrap(), m.modified().unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, "", &mut out);
        out
    }

    /// The folder holds only `keep`: no `.part`, no work folder, no half-written archive.
    fn only(dir: &Path, keep: &[&Path]) {
        let left: Vec<PathBuf> = fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| !keep.contains(&p.as_path())).collect();
        assert!(left.is_empty(), "left behind: {left:?}");
    }

    /// Converts `src` and extracts both: the same files with the same bytes and times, the same folders (empty ones too).
    fn round_trip(src: &Path, format: Format) {
        let mut last = Progress::default();
        let made = convert(src, format, 5, &mut |p| last = p, &|| false).unwrap().path;
        let ext = format!(".{}", format.extension());
        assert!(made.to_string_lossy().ends_with(&ext), "{}", made.display());
        assert!(last.done_bytes == last.total_bytes && last.total_bytes > 0, "{last:?}");
        let (want, got) = (tmp("want"), tmp("got"));
        extract(src, &want, &mut |_| {}, &|| false).unwrap();
        extract(&made, &got, &mut |_| {}, &|| false).unwrap();
        let (want_all, got_all) = (snapshot(&want), snapshot(&got));
        assert_eq!(want_all.keys().collect::<Vec<_>>(), got_all.keys().collect::<Vec<_>>(), "{} -> {ext}", src.display());
        assert!(want_all.keys().any(|k| k.ends_with("boş klasör")), "{want_all:?}");
        for (name, (dir, bytes, t)) in &want_all {
            let (got_dir, got_bytes, got_t) = &got_all[name];
            assert_eq!(dir, got_dir, "{name}");
            assert!(bytes == got_bytes, "{name}: the bytes differ ({} -> {ext})", src.display());
            if !dir {
                let diff = t.duration_since(*got_t).unwrap_or_else(|e| e.duration());
                assert!(diff <= Duration::from_secs(2), "{name}: {diff:?} ({} -> {ext})", src.display());
            }
        }
        let _ = fs::remove_file(&made);
        let _ = fs::remove_dir_all(&want);
        let _ = fs::remove_dir_all(&got);
        only(src.parent().unwrap(), &[src, &src.parent().unwrap().join("proje")]);
    }

    fn source(base: &Path, format: Format, name: &str) -> PathBuf {
        let root = tree(base);
        let arch = base.join(name);
        compress(&[root], &arch, format, 5, &mut |_| {}, &|| false).unwrap();
        arch
    }

    #[test]
    fn a_zip_converts_into_every_format() {
        let base = tmp("zip");
        let zip = source(&base, Format::Zip, "kaynak.zip");
        for format in [Format::TarZst, Format::SevenZ, Format::Zip, Format::Tar, Format::TarGz] {
            round_trip(&zip, format);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_7z_converts_into_zip_and_tar_zst() {
        let base = tmp("7z");
        let sz = source(&base, Format::SevenZ, "kaynak.7z");
        round_trip(&sz, Format::Zip);
        round_trip(&sz, Format::TarZst);
        let _ = fs::remove_dir_all(&base);
    }

    /// A tar is read through twice for a 7z (its members first): both ways give the same archive.
    #[test]
    fn a_tar_gz_converts_into_zip_and_7z() {
        let base = tmp("targz");
        let tgz = source(&base, Format::TarGz, "kaynak.tar.gz");
        round_trip(&tgz, Format::Zip);
        round_trip(&tgz, Format::SevenZ);
        let _ = fs::remove_dir_all(&base);
    }

    /// A script stays one that runs, and a private file private, whatever the archive is turned into.
    #[cfg(unix)]
    #[test]
    fn a_conversion_keeps_the_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let base = tmp("modes");
        let root = base.join("app");
        fs::create_dir_all(root.join("private")).unwrap();
        let set = |name: &str, mode| fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap();
        for (name, mode) in [("run.sh", 0o755), ("key.txt", 0o600), ("empty.sh", 0o700)] {
            fs::write(root.join(name), if name == "empty.sh" { "" } else { "x" }).unwrap();
            set(name, mode);
        }
        set("private", 0o700);
        for (from, name) in [(Format::Zip, "a.zip"), (Format::SevenZ, "b.7z"), (Format::TarGz, "c.tar.gz")] {
            let src = base.join(name);
            compress(&[root.clone()], &src, from, 5, &mut |_| {}, &|| false).unwrap();
            for into in [Format::Zip, Format::SevenZ, Format::Tar] {
                let made = convert(&src, into, 5, &mut |_| {}, &|| false).unwrap().path;
                let got = tmp("modes-got");
                extract(&made, &got, &mut |_| {}, &|| false).unwrap();
                for (name, mode) in [("run.sh", 0o755), ("key.txt", 0o600), ("empty.sh", 0o700), ("private", 0o700)] {
                    let m = fs::metadata(got.join("app").join(name)).unwrap().permissions().mode() & 0o777;
                    assert_eq!(format!("{m:o}"), format!("{mode:o}"), "{name}: {} -> {into:?}", src.display());
                }
                let _ = fs::remove_file(&made);
                let _ = fs::remove_dir_all(&got);
            }
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_rar_converts_into_tar_zst() {
        use rar::fixture::{Item, volume};
        let base = tmp("rar");
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let items = [Item::Dir("d"), Item::File("d/a.txt", b"bir"), Item::File("b.bin", &big), Item::Dir("bos")];
        let rar = base.join("kaynak.rar");
        fs::write(&rar, volume(&items, 0, false)).unwrap();
        let made = convert(&rar, Format::TarZst, 5, &mut |_| {}, &|| false).unwrap().path;
        let got = tmp("rar-got");
        extract(&made, &got, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(got.join("d/a.txt")).unwrap(), b"bir");
        assert_eq!(fs::read(got.join("b.bin")).unwrap(), big);
        assert!(got.join("bos").is_dir());
        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&got);
    }

    /// No password is asked here: a protected archive fails before anything is written, as its extraction does.
    #[test]
    fn a_password_source_fails_and_leaves_nothing() {
        let base = tmp("pw");
        let root = tree(&base);
        for (format, name, into) in [(Format::Zip, "gizli.zip", Format::TarZst), (Format::SevenZ, "gizli.7z", Format::Zip)] {
            let arch = base.join(name);
            let opts = CompressOptions { password: Some("gizli-şifre".into()), ..Default::default() };
            compress_with(&[root.clone()], &arch, format, 5, &opts, &mut |_| {}, &|| false).unwrap();
            let e = convert(&arch, into, 5, &mut |_| {}, &|| false).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Required), "{name}: {e:#}");
            only(&base, &[&root, &arch, &base.join("gizli.zip")]);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// A cancel while the new archive is being written stops the source and the writer and leaves no part of it.
    #[test]
    fn a_cancel_while_writing_leaves_nothing() {
        let base = tmp("cancel");
        let zip = source(&base, Format::Zip, "kaynak.zip");
        let tgz = base.join("kaynak.tar.gz");
        compress(&[base.join("proje")], &tgz, Format::TarGz, 5, &mut |_| {}, &|| false).unwrap();
        // from the first check after the new archive's `.part` appears (counting checks or progress depends on timing)
        let writing = || fs::read_dir(&base).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".part"));
        for (src, format) in [(&zip, Format::Zip), (&zip, Format::SevenZ), (&zip, Format::TarZst), (&tgz, Format::Zip), (&tgz, Format::SevenZ)] {
            let e = convert(src, format, 5, &mut |_| {}, &writing).unwrap_err();
            assert!(e.downcast_ref::<Cancelled>().is_some(), "{} -> {format:?}: {e:#}", src.display());
            only(&base, &[&zip, &tgz, &base.join("proje")]);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// The names are checked as an extraction checks them: an archive with a name that climbs out writes nothing.
    #[test]
    fn a_name_that_climbs_out_stops_it_before_anything_is_written() {
        let base = tmp("slip");
        let arch = base.join("kotu.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zw.start_file("iyi.txt", o).unwrap();
            zw.write_all(b"ok").unwrap();
            zw.start_file("../evil.txt", o).unwrap();
            zw.write_all(b"pwn").unwrap();
            zw.finish().unwrap();
        }
        let e = convert(&arch, Format::TarZst, 5, &mut |_| {}, &|| false).unwrap_err();
        assert!(e.to_string().contains("Güvensiz"), "{e:#}");
        only(&base, &[&arch]);
        let _ = fs::remove_dir_all(&base);
    }

    /// The new archive lists the same names and folders as the source.
    #[test]
    fn the_members_are_listed_as_in_the_source() {
        let base = tmp("names");
        let zip = source(&base, Format::Zip, "kaynak.zip");
        let names = |p: &Path| {
            let mut v: Vec<(String, bool)> = list(p).unwrap().into_iter().map(|e| (e.path.trim_end_matches('/').to_string(), e.is_dir)).collect();
            v.sort();
            v
        };
        for format in [Format::TarZst, Format::SevenZ] {
            let made = convert(&zip, format, 5, &mut |_| {}, &|| false).unwrap().path;
            assert_eq!(names(&made), names(&zip), "{format:?}");
            let _ = fs::remove_file(&made);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// A tar of these: name, kind, data (for a link what it leads to).
    fn tar_of(path: &Path, items: &[(&str, tar::EntryType, &[u8])]) {
        let mut tb = tar::Builder::new(File::create(path).unwrap());
        for (name, kind, data) in items {
            let link = kind.is_symlink() || kind.is_hard_link();
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_mtime(1_600_000_000);
            h.set_entry_type(*kind);
            h.set_size(if link { 0 } else { data.len() as u64 });
            crate::edit::tar_names(&mut tb, &mut h, name.as_bytes(), link.then_some(*data)).unwrap();
            tb.append(&h, if link { &[] } else { *data }).unwrap();
        }
        tb.into_inner().unwrap();
    }

    /// tar packs a file with two names (hard links) once: the second name was missing from the new archive, and nothing said so.
    #[test]
    fn the_second_names_of_a_tars_files_are_converted_too() {
        use tar::EntryType as T;
        let base = tmp("hard");
        let src = base.join("a.tar");
        // (over what is held in memory, so the tar is read once for each of its names)
        let big: Vec<u8> = (0..HELD as u32 + 5).map(|i| (i >> 9) as u8).collect();
        tar_of(
            &src,
            &[
                ("early.txt", T::Link, b"p/one.txt"),
                ("p/", T::Directory, b""),
                ("p/one.txt", T::Regular, b"content"),
                ("p/two.txt", T::Link, b"p/one.txt"),
                ("p/one.txt", T::Link, b"p/one.txt"),
                ("three.txt", T::Link, b"./p/two.txt"),
                ("big.bin", T::Regular, &big),
                ("big 2.bin", T::Link, b"big.bin"),
                ("big 3.bin", T::Link, b"big.bin"),
                ("empty.txt", T::Regular, b""),
                ("empty 2.txt", T::Link, b"empty.txt"),
                ("lost.txt", T::Link, b"p/not here.txt"),
                ("last.txt", T::Regular, b"last"),
            ],
        );
        for format in [Format::Zip, Format::SevenZ, Format::Tar, Format::TarGz, Format::TarZst] {
            let made = convert(&src, format, 1, &mut |_| {}, &|| false).unwrap();
            assert_eq!(made.links_left_out, 1, "{format:?}: the one that leads nowhere is counted");
            let got = tmp("hard-got");
            extract(&made.path, &got, &mut |_| {}, &|| false).unwrap();
            let all: Vec<(String, Vec<u8>)> = snapshot(&got).into_iter().filter(|(_, f)| !f.0).map(|(name, f)| (name, f.1)).collect();
            let want: [(&str, &[u8]); 10] = [
                ("big 2.bin", &big),
                ("big 3.bin", &big),
                ("big.bin", &big),
                ("early.txt", b"content"),
                ("empty 2.txt", b""),
                ("empty.txt", b""),
                ("last.txt", b"last"),
                ("p/one.txt", b"content"),
                ("p/two.txt", b"content"),
                ("three.txt", b"content"),
            ];
            assert_eq!(all.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), want.map(|f| f.0), "{format:?}");
            assert!(all.iter().zip(want).all(|(got, want)| got.1 == want.1), "{format:?}: the bytes differ");
            let _ = fs::remove_file(&made.path);
            let _ = fs::remove_dir_all(&got);
        }
        only(&base, &[&src]);
        let _ = fs::remove_dir_all(&base);
    }

    /// WinRAR stores files with the same content once when asked to: the others were missing from the new archive (issue #8555).
    #[test]
    fn files_a_rar_stores_as_the_same_as_another_are_converted_too() {
        use rar::fixture::{Item, volume};
        let base = tmp("rar-same");
        let src = base.join("a.rar");
        // (over what is held in memory, so the RAR is read once for each of its names)
        let big: Vec<u8> = (0..HELD as u32 + 5).map(|i| (i >> 9) as u8).collect();
        let items = [
            Item::File("p/one.txt", b"content"),
            Item::Copy("p/two.txt", "p/one.txt", 7),
            Item::Copy("three.txt", "p/two.txt", 7),
            Item::File("big.bin", &big),
            Item::Copy("big 2.bin", "big.bin", big.len() as u64),
            Item::Copy("big 3.bin", "big.bin", big.len() as u64),
            Item::File("empty.txt", b""),
            Item::Copy("empty 2.txt", "empty.txt", 0),
            // (a name that is no member before it: not looked for on the disk)
            Item::Copy("lost.txt", "C:/Windows/win.ini", 9),
            Item::File("last.txt", b"last"),
        ];
        fs::write(&src, volume(&items, 0, false)).unwrap();
        for format in [Format::Zip, Format::SevenZ, Format::Tar, Format::TarGz, Format::TarZst] {
            let mut last = Progress::default();
            let made = convert(&src, format, 1, &mut |p| last = p, &|| false).unwrap();
            assert_eq!(made.links_left_out, 1, "{format:?}: the one that leads nowhere is counted");
            assert_eq!(last.done_bytes, last.total_bytes, "{format:?}");
            let (want, got) = (tmp("rar-same-want"), tmp("rar-same-got"));
            extract(&src, &want, &mut |_| {}, &|| false).unwrap();
            extract(&made.path, &got, &mut |_| {}, &|| false).unwrap();
            let files = |dir: &Path| snapshot(dir).into_iter().filter(|(_, f)| !f.0).map(|(name, f)| (name, f.1)).collect::<Vec<_>>();
            let (want_files, got_files) = (files(&want), files(&got));
            assert_eq!(want_files.len(), 9);
            assert_eq!(got_files.iter().map(|f| &f.0).collect::<Vec<_>>(), want_files.iter().map(|f| &f.0).collect::<Vec<_>>(), "{format:?}");
            assert!(got_files == want_files, "{format:?}: the bytes differ");
            let _ = fs::remove_file(&made.path);
            let _ = fs::remove_dir_all(&want);
            let _ = fs::remove_dir_all(&got);
        }
        // a cancel while the RAR is read again, for "big 2.bin" and for "big 3.bin", leaves nothing behind
        for read in [1, 2] {
            let past = Cell::new(false);
            let mut progress = |p: Progress| past.set(past.get() || p.done_bytes > read * big.len() as u64 + 1000);
            let e = convert(&src, Format::Zip, 1, &mut progress, &|| past.get()).unwrap_err();
            assert!(e.downcast_ref::<Cancelled>().is_some(), "{read}: {e:#}");
        }
        only(&base, &[&src]);
        let _ = fs::remove_dir_all(&base);
    }

    /// A symbolic link stays one, whatever the archive is turned into and back; one without a usable target is counted.
    #[test]
    fn a_symbolic_link_stays_one_in_the_new_archive() {
        use tar::EntryType as T;
        let base = tmp("sym");
        let (src, long) = (base.join("a.tar"), "x".repeat(5000));
        tar_of(
            &src,
            &[("lib/real.txt", T::Regular, b"real"), ("lib/current", T::Symlink, "çğ/real.txt".as_bytes()), ("too long", T::Symlink, long.as_bytes())],
        );
        for format in [Format::Zip, Format::SevenZ, Format::Tar, Format::TarZst] {
            let made = convert(&src, format, 5, &mut |_| {}, &|| false).unwrap();
            assert_eq!(made.links_left_out, 1, "{format:?}");
            let mut listed: Vec<(String, bool)> = list(&made.path).unwrap().into_iter().map(|e| (e.path, e.is_link)).collect();
            listed.sort();
            assert_eq!(listed, [("lib/current".to_string(), true), ("lib/real.txt".to_string(), false)], "{format:?}");
            let back = convert(&made.path, Format::Tar, 5, &mut |_| {}, &|| false).unwrap();
            assert_eq!(back.links_left_out, 0, "{format:?}");
            let mut ar = tar::Archive::new(File::open(&back.path).unwrap());
            let to: Vec<Vec<u8>> = ar.entries().unwrap().map(|e| e.unwrap()).filter(|e| e.header().entry_type().is_symlink()).map(|e| e.link_name_bytes().unwrap().into_owned()).collect();
            assert_eq!(to, ["çğ/real.txt".as_bytes()], "{format:?} and back");
            drop(ar);
            let _ = fs::remove_file(&made.path);
            let _ = fs::remove_file(&back.path);
        }
        only(&base, &[&src]);
        let _ = fs::remove_dir_all(&base);
    }
}
