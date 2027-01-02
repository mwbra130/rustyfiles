//! Our own ZIP writer: files are read, checksummed and Deflate-compressed on a pool of
//! threads; the calling thread writes the results in order (and reports progress, polls
//! cancellation). The `zip` crate compresses one file after another.
//!
//! * Memory: files up to [`IN_MEMORY`] are compressed whole in memory. Work is handed out in
//!   file order and its memory reserved in that order, so the next file to write always has
//!   its share: no deadlock, at most [`BUDGET`] (or one big file) in flight.
//! * Bigger files are compressed by the writer itself, streaming, and their local header is
//!   patched afterwards (the output is a file, so it can seek back).
//! * Format: UTF-8 names (flag bit 11), DOS time + the Unix "UT" extra field, Deflate or
//!   stored (whatever is smaller), ZIP64 where sizes, offsets or the entry count need it.
//! * A password goes through the `zip` crate (WinZip AES), see [`write_aes`]: the same pool
//!   has it seal each small file alone, so the key derivation every file needs runs in parallel.

use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use flate2::Compression;
use flate2::write::DeflateEncoder;

use super::{CompressCtx, Item, timeconv};

// tests use a small threshold so the streaming path runs on small files
const IN_MEMORY: u64 = if cfg!(test) { 64 << 10 } else { 64 << 20 };
const BUDGET: u64 = 512 << 20;
const STORED: u16 = 0;
const DEFLATE: u16 = 8;

/// One file, compressed.
struct Packed {
    method: u16,
    crc: u32,
    size: u64,
    data: Vec<u8>,
}

/// What the writer needs to know about a written entry (for the central directory).
struct Written {
    name: Vec<u8>,
    method: u16,
    crc: u32,
    size: u64,
    packed: u64,
    offset: u64,
    dos: (u16, u16),
    unix: Option<u32>,
    is_dir: bool,
    mode: u32,
}

fn dos_time(t: Option<SystemTime>) -> (u16, u16) {
    match t.and_then(timeconv::systemtime_to_local_fields) {
        Some((y, mo, d, h, mi, s)) if y >= 1980 => {
            let y = (y - 1980).min(127);
            ((u16::from(h) << 11) | (u16::from(mi) << 5) | (u16::from(s) / 2), (y << 9) | (u16::from(mo) << 5) | u16::from(d))
        }
        _ => (0, (1 << 5) | 1), // 1980-01-01
    }
}

fn unix_secs(t: Option<SystemTime>) -> Option<u32> {
    t?.duration_since(SystemTime::UNIX_EPOCH).ok().and_then(|d| u32::try_from(d.as_secs()).ok())
}

/// Reads and compresses one file in memory (stored when Deflate doesn't help, and for a link).
fn pack(item: &Item, level: u32) -> Result<Packed> {
    // the listed size sizes the buffer, so reading does not copy the file through doublings;
    // capacity only, so a file that grew or shrank since it was listed still reads as it is
    let mut raw = Vec::with_capacity(item.size.min(IN_MEMORY) as usize);
    item.open()
        .and_then(|mut f| f.read_to_end(&mut raw))
        .with_context(|| crate::tr::tr("Dosya okunamadı: {path}").replace("{path}", &item.path.display().to_string()))?;
    pack_bytes(raw, if item.is_link() { 0 } else { level })
}

fn pack_bytes(raw: Vec<u8>, level: u32) -> Result<Packed> {
    let crc = crc32fast::hash(&raw);
    let size = raw.len() as u64;
    if level == 0 || raw.is_empty() {
        return Ok(Packed { method: STORED, crc, size, data: raw });
    }
    let mut enc = DeflateEncoder::new(Vec::with_capacity(raw.len() / 2 + 64), Compression::new(level.min(9)));
    enc.write_all(&raw)?;
    let data = enc.finish()?;
    if data.len() as u64 >= size {
        Ok(Packed { method: STORED, crc, size, data: raw })
    } else {
        Ok(Packed { method: DEFLATE, crc, size, data })
    }
}

/// Hands out work in item order, with memory reserved in that order.
struct Dispatch {
    next: usize,
    reserved: u64,
}

struct Pool<'a, T> {
    items: &'a [Item],
    work: &'a (dyn Fn(&Item) -> Result<T> + Sync),
    dispatch: Mutex<Dispatch>,
    room: Condvar,
    done: Mutex<BTreeMap<usize, Result<T>>>,
    ready: Condvar,
    stop: AtomicBool,
}

impl<'a, T> Pool<'a, T> {
    fn new(items: &'a [Item], work: &'a (dyn Fn(&Item) -> Result<T> + Sync)) -> Self {
        Pool {
            items,
            work,
            dispatch: Mutex::new(Dispatch { next: 0, reserved: 0 }),
            room: Condvar::new(),
            done: Mutex::new(BTreeMap::new()),
            ready: Condvar::new(),
            stop: AtomicBool::new(false),
        }
    }

    fn in_memory(&self, i: usize) -> bool {
        let it = &self.items[i];
        !it.is_dir && it.size <= IN_MEMORY
    }

    fn worker(&self) {
        loop {
            // take the next in-memory file, once its memory fits (or nothing else is held)
            let i = {
                let mut d = self.dispatch.lock().unwrap();
                loop {
                    if self.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    while d.next < self.items.len() && !self.in_memory(d.next) {
                        d.next += 1;
                    }
                    if d.next >= self.items.len() {
                        return;
                    }
                    let need = self.items[d.next].size.max(1) * 2;
                    if d.reserved == 0 || d.reserved + need <= BUDGET {
                        d.reserved += need;
                        d.next += 1;
                        break d.next - 1;
                    }
                    d = self.room.wait(d).unwrap();
                }
            };
            let r = (self.work)(&self.items[i]);
            self.done.lock().unwrap().insert(i, r);
            self.ready.notify_all();
        }
    }

    fn release(&self, i: usize) {
        let need = self.items[i].size.max(1) * 2;
        let mut d = self.dispatch.lock().unwrap();
        d.reserved = d.reserved.saturating_sub(need);
        drop(d);
        self.room.notify_all();
    }

    /// Waits for item `i`'s result, polling `cancelled` meanwhile.
    fn take(&self, i: usize, cancelled: &dyn Fn() -> bool) -> Option<Result<T>> {
        wait_for(&self.done, &self.ready, i, cancelled)
    }
}

/// Waits for result `i` in `done`, polling `cancelled` meanwhile; `None` when cancelled.
fn wait_for<T>(done: &Mutex<BTreeMap<usize, Result<T>>>, ready: &Condvar, i: usize, cancelled: &dyn Fn() -> bool) -> Option<Result<T>> {
    let mut done = done.lock().unwrap();
    loop {
        if let Some(r) = done.remove(&i) {
            return Some(r);
        }
        if cancelled() {
            return None;
        }
        done = ready.wait_timeout(done, std::time::Duration::from_millis(25)).unwrap().0;
    }
}

/// Counts bytes written (the output position, for header offsets).
struct Out<W: Write + Seek> {
    w: W,
    pos: u64,
}

impl<W: Write + Seek> Out<W> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }
}

/// Little-endian field writer.
#[derive(Default)]
struct Le(Vec<u8>);

impl Le {
    fn u16(&mut self, v: u16) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(&mut self, v: &[u8]) -> &mut Self {
        self.0.extend_from_slice(v);
        self
    }
}

const U32_MAX: u64 = 0xFFFF_FFFF;

/// "UT" extra field with the modification time.
fn ut_extra(unix: Option<u32>) -> Vec<u8> {
    match unix {
        Some(t) => {
            let mut e = Le::default();
            e.u16(0x5455).u16(5).bytes(&[1]).u32(t);
            e.0
        }
        None => Vec::new(),
    }
}

/// Local header. `zip64`: sizes go in a ZIP64 extra field (0xFFFFFFFF in the header).
fn local_header(w: &Written, zip64: bool) -> Vec<u8> {
    let mut extra = ut_extra(w.unix);
    let (s32, p32) = if zip64 {
        let mut z = Le::default();
        z.u16(1).u16(16).u64(w.size).u64(w.packed);
        extra.extend_from_slice(&z.0);
        (U32_MAX as u32, U32_MAX as u32)
    } else {
        (w.size as u32, w.packed as u32)
    };
    let mut h = Le::default();
    h.u32(0x0403_4b50)
        .u16(if zip64 { 45 } else { 20 })
        .u16(1 << 11)
        .u16(w.method)
        .u16(w.dos.0)
        .u16(w.dos.1)
        .u32(w.crc)
        .u32(p32)
        .u32(s32)
        .u16(w.name.len() as u16)
        .u16(extra.len() as u16)
        .bytes(&w.name)
        .bytes(&extra);
    h.0
}

fn central_entry(w: &Written, force64: bool) -> Vec<u8> {
    let mut z = Le::default();
    let big_size = force64 || w.size >= U32_MAX;
    let big_packed = force64 || w.packed >= U32_MAX;
    let big_off = force64 || w.offset >= U32_MAX;
    if big_size {
        z.u64(w.size);
    }
    if big_packed {
        z.u64(w.packed);
    }
    if big_off {
        z.u64(w.offset);
    }
    let mut extra = ut_extra(w.unix);
    let zip64 = !z.0.is_empty();
    if zip64 {
        let mut x = Le::default();
        x.u16(1).u16(z.0.len() as u16).bytes(&z.0);
        extra.extend_from_slice(&x.0);
    }
    let pick = |big: bool, v: u64| if big { U32_MAX as u32 } else { v as u32 };
    let mut h = Le::default();
    h.u32(0x0201_4b50)
        .u16(if w.mode != 0 { 3 << 8 } else { 0 } | 45) // made by: Unix (readers then look for a mode) or MS-DOS, spec 4.5
        .u16(if zip64 { 45 } else { 20 })
        .u16(1 << 11)
        .u16(w.method)
        .u16(w.dos.0)
        .u16(w.dos.1)
        .u32(w.crc)
        .u32(pick(big_packed, w.packed))
        .u32(pick(big_size, w.size))
        .u16(w.name.len() as u16)
        .u16(extra.len() as u16)
        .u16(0)
        .u16(0)
        .u16(0)
        .u32((w.mode << 16) | if w.is_dir { 0x10 } else { 0x20 })
        .u32(pick(big_off, w.offset))
        .bytes(&w.name)
        .bytes(&extra);
    h.0
}

/// Writes `items` as a ZIP to `part`. `force64` (tests) writes every ZIP64 record.
pub(crate) fn write(items: &[Item], part: &mut crate::Part, level: u32, ctx: &mut CompressCtx, force64: bool) -> Result<()> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 32);
    let pack_one = |item: &Item| pack(item, level);
    let pool = Pool::new(items, &pack_one);
    let shown = part.path().display().to_string();
    let mut out = Out { w: BufWriter::with_capacity(1 << 20, part), pos: 0 };
    let mut written: Vec<Written> = Vec::with_capacity(items.len());
    let res = std::thread::scope(|s| -> Result<()> {
        for _ in 0..threads {
            s.spawn(|| pool.worker());
        }
        let r = (|| -> Result<()> {
            for (i, item) in items.iter().enumerate() {
                if (ctx.cancelled)() {
                    ctx.was_cancelled = true;
                    bail!("iptal");
                }
                let name = if item.is_dir { format!("{}/", item.name.trim_end_matches('/')) } else { item.name.clone() };
                let mut w = Written {
                    name: name.into_bytes(),
                    method: STORED,
                    crc: 0,
                    size: 0,
                    packed: 0,
                    offset: out.pos,
                    dos: dos_time(item.mtime),
                    unix: unix_secs(item.mtime),
                    is_dir: item.is_dir,
                    mode: item.mode,
                };
                ctx.current = item.name.clone();
                if item.is_dir {
                    out.put(&local_header(&w, force64))?;
                } else if pool.in_memory(i) {
                    let Some(p) = pool.take(i, ctx.cancelled) else {
                        ctx.was_cancelled = true;
                        bail!("iptal");
                    };
                    let p = p?;
                    (w.method, w.crc, w.size, w.packed) = (p.method, p.crc, p.size, p.data.len() as u64);
                    let zip64 = force64 || w.size >= U32_MAX || w.packed >= U32_MAX;
                    out.put(&local_header(&w, zip64))?;
                    out.put(&p.data).with_context(|| crate::tr::tr("Yazılamadı: {path}").replace("{path}", &shown))?;
                    drop(p);
                    pool.release(i);
                    ctx.done += w.size;
                } else {
                    let mut src = File::open(&item.path).with_context(|| crate::tr::tr("Dosya açılamadı: {path}").replace("{path}", &item.path.display().to_string()))?;
                    stream_big(&mut out, &mut w, &mut src, &item.path.display().to_string(), level, ctx)?;
                }
                ctx.emit(false);
                written.push(w);
            }
            Ok(())
        })();
        // workers stop at their next file (after an error / cancel), or ran out of work
        pool.stop.store(true, Ordering::Relaxed);
        pool.room.notify_all();
        r
    });
    res?;
    central(&mut out, &written, force64)
}

/// A conversion's members as a ZIP: the small ones compressed in memory by a pool, written in order; big ones streamed.
pub(crate) fn write_stream(s: &mut crate::convert::Stream, part: &mut crate::Part, level: u32, ctx: &mut CompressCtx) -> Result<()> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 32);
    let (jobs, inbox) = std::sync::mpsc::channel::<(usize, Vec<u8>, u32)>();
    let inbox = Mutex::new(inbox);
    let done = Mutex::new(BTreeMap::new());
    let ready = Condvar::new();
    let stop = AtomicBool::new(false);
    let shown = part.path().display().to_string();
    let mut out = Out { w: BufWriter::with_capacity(1 << 20, part), pos: 0 };
    let mut q = Queue { waiting: VecDeque::new(), held: 0, written: Vec::new() };
    std::thread::scope(|sc| -> Result<()> {
        for _ in 0..threads {
            sc.spawn(|| loop {
                let job = inbox.lock().unwrap().recv();
                let Ok((i, raw, level)) = job else { return };
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let r = pack_bytes(raw, level);
                done.lock().unwrap().insert(i, r);
                ready.notify_all();
            });
        }
        // dropped however the loop ends, so that the workers end
        let jobs = jobs;
        let r = (|| -> Result<()> {
            let mut next = 0usize;
            loop {
                while q.put(&mut out, &done, &ready, &shown, ctx, false)? {}
                let Some(m) = s.next_member()? else { break };
                let t = Some(m.mtime.unwrap_or_else(SystemTime::now));
                let name = if m.is_dir { format!("{}/", m.name) } else { m.name.clone() };
                let mut w = Written { name: name.into_bytes(), method: STORED, crc: 0, size: 0, packed: 0, offset: 0, dos: dos_time(t), unix: unix_secs(t), is_dir: m.is_dir, mode: m.unix_mode() };
                if m.is_dir {
                    q.waiting.push_back((w, None));
                } else if m.size <= IN_MEMORY {
                    let mut raw = Vec::with_capacity(m.size as usize);
                    s.read_to_end(&mut raw)?;
                    let need = m.size.max(1) * 2;
                    while q.held > 0 && q.held + need > BUDGET {
                        q.put(&mut out, &done, &ready, &shown, ctx, true)?;
                    }
                    jobs.send((next, raw, if m.link { 0 } else { level })).map_err(|e| io::Error::other(e.to_string()))?;
                    q.held += need;
                    q.waiting.push_back((w, Some((next, need))));
                    next += 1;
                } else {
                    while q.put(&mut out, &done, &ready, &shown, ctx, true)? {}
                    w.offset = out.pos;
                    stream_big(&mut out, &mut w, s, &m.name, level, ctx)?;
                    q.written.push(w);
                }
            }
            while q.put(&mut out, &done, &ready, &shown, ctx, true)? {}
            Ok(())
        })();
        stop.store(true, Ordering::Relaxed);
        drop(jobs);
        r
    })?;
    central(&mut out, &q.written, false)
}

/// A stream's members waiting for their turn: the entry, and the job and the memory of its data (none for a folder).
struct Queue {
    waiting: VecDeque<(Written, Option<(usize, u64)>)>,
    held: u64,
    written: Vec<Written>,
}

impl Queue {
    /// Writes the front member; with `wait` also when its data is still being compressed. `false` when nothing was written.
    fn put<W: Write + Seek>(
        &mut self,
        out: &mut Out<W>,
        done: &Mutex<BTreeMap<usize, Result<Packed>>>,
        ready: &Condvar,
        shown: &str,
        ctx: &mut CompressCtx,
        wait: bool,
    ) -> Result<bool> {
        let Some(job) = self.waiting.front().map(|(_, job)| *job) else { return Ok(false) };
        let packed = match job {
            None => None,
            Some((i, _)) if !wait && !done.lock().unwrap().contains_key(&i) => return Ok(false),
            Some((i, need)) => {
                let Some(p) = wait_for(done, ready, i, ctx.cancelled) else {
                    ctx.was_cancelled = true;
                    bail!("iptal");
                };
                self.held -= need;
                Some(p?)
            }
        };
        let (mut w, _) = self.waiting.pop_front().unwrap();
        w.offset = out.pos;
        match packed {
            None => out.put(&local_header(&w, false))?,
            Some(p) => {
                (w.method, w.crc, w.size, w.packed) = (p.method, p.crc, p.size, p.data.len() as u64);
                out.put(&local_header(&w, w.size >= U32_MAX || w.packed >= U32_MAX))?;
                out.put(&p.data).with_context(|| crate::tr::tr("Yazılamadı: {path}").replace("{path}", shown))?;
            }
        }
        self.written.push(w);
        Ok(true)
    }
}

/// The central directory and its end records, after the entries.
fn central<W: Write + Seek>(out: &mut Out<W>, written: &[Written], force64: bool) -> Result<()> {
    let cd_start = out.pos;
    for w in written {
        out.put(&central_entry(w, force64))?;
    }
    let cd_size = out.pos - cd_start;
    let n = written.len() as u64;
    if force64 || n >= 0xFFFF || cd_start >= U32_MAX || cd_size >= U32_MAX {
        let z64 = out.pos;
        let mut e = Le::default();
        e.u32(0x0606_4b50).u64(44).u16(45).u16(45).u32(0).u32(0).u64(n).u64(n).u64(cd_size).u64(cd_start);
        e.u32(0x0706_4b50).u32(0).u64(z64).u32(1);
        out.put(&e.0)?;
    }
    let mut e = Le::default();
    let c16 = |v: u64| if force64 || v >= 0xFFFF { 0xFFFF } else { v as u16 };
    let c32 = |v: u64| if force64 || v >= U32_MAX { U32_MAX as u32 } else { v as u32 };
    e.u32(0x0605_4b50).u16(0).u16(0).u16(c16(n)).u16(c16(n)).u32(c32(cd_size)).u32(c32(cd_start)).u16(0);
    out.put(&e.0)?;
    out.w.flush()?;
    Ok(())
}

/// A big file: Deflate-streamed by the writer, then its local header patched in place.
fn stream_big<W: Write + Seek>(out: &mut Out<W>, w: &mut Written, src: &mut dyn Read, shown: &str, level: u32, ctx: &mut CompressCtx) -> Result<()> {
    // ZIP64 header layout from the start, so the patch has room for any size
    w.method = if level == 0 { STORED } else { DEFLATE };
    let header = local_header(w, true);
    out.put(&header)?;
    let data_start = out.pos;
    let mut buf = vec![0u8; 1 << 20];
    // ParDeflate checksums what it compresses, so only a stored file is checksummed here
    let mut feed = |sink: &mut dyn Write, mut crc: Option<&mut crc32fast::Hasher>| -> Result<u64> {
        let mut size = 0u64;
        loop {
            if (ctx.cancelled)() {
                ctx.was_cancelled = true;
                bail!("iptal");
            }
            let k = src.read(&mut buf).with_context(|| crate::tr::tr("Okunamadı: {path}").replace("{path}", shown))?;
            if k == 0 {
                return Ok(size);
            }
            if let Some(crc) = crc.as_mut() {
                crc.update(&buf[..k]);
            }
            sink.write_all(&buf[..k])?;
            size += k as u64;
            ctx.done += k as u64;
            ctx.emit(false);
        }
    };
    let (crc, size) = if level == 0 {
        let mut crc = crc32fast::Hasher::new();
        let size = feed(&mut out.w, Some(&mut crc))?;
        (crc.finalize(), size)
    } else {
        let mut enc = crate::pardeflate::ParDeflate::new(&mut out.w, level);
        feed(&mut enc, None)?;
        let (_, totals) = enc.finish()?;
        (totals.crc, totals.size)
    };
    // where the encoder stopped = the end of the data
    out.w.flush()?;
    let end = out.w.seek(SeekFrom::Current(0))?;
    out.pos = end;
    (w.crc, w.size, w.packed) = (crc, size, end - data_start);
    let patched = local_header(w, true);
    debug_assert_eq!(patched.len(), header.len());
    out.w.seek(SeekFrom::Start(w.offset))?;
    out.w.write_all(&patched)?;
    out.w.seek(SeekFrom::Start(end))?;
    Ok(())
}

/// A ZIP with WinZip AES-256: the pool seals small files alone, this thread merges them in order.
pub(crate) fn write_aes(items: &[Item], part: &mut crate::Part, level: u32, password: &str, ctx: &mut CompressCtx) -> Result<()> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 32);
    let seal_one = |item: &Item| seal(item, level, password);
    let pool = Pool::new(items, &seal_one);
    let mut zw = zip::ZipWriter::new(BufWriter::with_capacity(crate::CHUNK, part));
    std::thread::scope(|s| -> Result<()> {
        for _ in 0..threads {
            s.spawn(|| pool.worker());
        }
        let r = (|| -> Result<()> {
            for (i, item) in items.iter().enumerate() {
                if !pool.in_memory(i) {
                    crate::zip_put(&mut zw, item, level, Some(password.as_bytes()), ctx)?;
                    continue;
                }
                if (ctx.cancelled)() {
                    ctx.was_cancelled = true;
                    bail!("iptal");
                }
                ctx.current = item.name.clone();
                let Some(sealed) = pool.take(i, ctx.cancelled) else {
                    ctx.was_cancelled = true;
                    bail!("iptal");
                };
                let (one, size) = sealed?;
                // its local header and data are copied as they are
                zw.merge_archive(zip::ZipArchive::new(io::Cursor::new(one))?)?;
                pool.release(i);
                ctx.done += size;
                ctx.emit(false);
            }
            Ok(())
        })();
        pool.stop.store(true, Ordering::Relaxed);
        pool.room.notify_all();
        r
    })?;
    zw.finish()?.flush()?;
    Ok(())
}

/// One file as a one-entry archive in memory, with a salt of its own; and the bytes read.
fn seal(item: &Item, level: u32, password: &str) -> Result<(Vec<u8>, u64)> {
    let src = item.open().with_context(|| crate::tr::tr("Dosya açılamadı: {path}").replace("{path}", &item.path.display().to_string()))?;
    let mut zw = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    zw.start_file(item.name.clone(), crate::zip_options(item, level).with_aes_encryption(zip::AesMode::Aes256, password))?;
    let n = io::copy(&mut io::BufReader::with_capacity(crate::CHUNK, src), &mut zw).with_context(|| format!("Eklenemedi: {}", item.path.display()))?;
    Ok((zw.finish()?.into_inner(), n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn tree(root: &Path) {
        let _ = fs::remove_dir_all(root);
        fs::create_dir_all(root.join("alt klasör/boş")).unwrap();
        fs::write(root.join("şiir.txt"), "Gökyüzü ışıl ışıl
".repeat(500)).unwrap();
        fs::write(root.join("boş.dat"), b"").unwrap();
        let rnd: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        fs::write(root.join("alt klasör/büyük-rastgele.bin"), &rnd).unwrap(); // > test threshold: streamed
        for i in 0..200 {
            fs::write(root.join(format!("alt klasör/f{i:03}.txt")), format!("satır {i}
").repeat(i + 1)).unwrap();
        }
    }

    fn items(root: &Path) -> Vec<Item> {
        super::super::collect(&[root.to_path_buf()], &[]).unwrap()
    }

    fn ctx<'a>(p: &'a mut dyn FnMut(super::super::Progress), c: &'a dyn Fn() -> bool) -> CompressCtx<'a> {
        CompressCtx { progress: p, cancelled: c, done: 0, total: 0, last_emit: 0, was_cancelled: false, current: String::new() }
    }

    /// [`write`] into `arch` itself.
    fn write_at(items: &[Item], arch: &Path, level: u32, cx: &mut CompressCtx, force64: bool) -> Result<()> {
        write(items, &mut crate::Part::One(crate::create_part(arch).unwrap(), arch.to_path_buf()), level, cx, force64)
    }

    /// Reads the archive back with the zip crate (an independent reader) and compares.
    fn check(arch: &Path, root: &Path) {
        let mut za = zip::ZipArchive::new(fs::File::open(arch).unwrap()).unwrap();
        let base = root.file_name().unwrap().to_string_lossy().into_owned();
        let mut files = 0;
        for i in 0..za.len() {
            let mut f = za.by_index(i).unwrap();
            let name = f.name().unwrap().to_string();
            let on_disk = root.parent().unwrap().join(name.trim_end_matches('/'));
            if f.is_dir() {
                assert!(on_disk.is_dir(), "{name}");
                continue;
            }
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            assert_eq!(got, fs::read(&on_disk).unwrap(), "{name}");
            assert!(name.starts_with(&base));
            files += 1;
        }
        assert_eq!(files, 203);
        // and with our own reader (rarchive), through extract
        let out = arch.with_extension("out");
        let _ = fs::remove_dir_all(&out);
        super::super::extract(arch, &out, &mut |_| {}, &|| false).unwrap();
        let a = out.join(&base).join("alt klasör/büyük-rastgele.bin");
        assert_eq!(fs::read(a).unwrap(), fs::read(root.join("alt klasör/büyük-rastgele.bin")).unwrap());
        assert!(out.join(&base).join("alt klasör/boş").is_dir());
        let _ = fs::remove_dir_all(&out);
    }

    fn base(tag: &str) -> PathBuf {
        let b = std::env::temp_dir().join(format!("rf-zipwrite-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&b);
        fs::create_dir_all(&b).unwrap();
        b
    }

    #[test]
    fn writes_a_zip_both_readers_accept() {
        let b = base("plain");
        let root = b.join("kaynak");
        tree(&root);
        for level in [0, 1, 6, 9] {
            let arch = b.join(format!("a{level}.zip"));
            let (mut p, c) = (|_| {}, || false);
            write_at(&items(&root), &arch, level, &mut ctx(&mut p, &c), false).unwrap();
            check(&arch, &root);
        }
        let _ = fs::remove_dir_all(&b);
    }

    /// A streamed file (over the in-memory limit) carries its checksum and size in the local
    /// header and the central directory, stored and deflated alike.
    #[test]
    fn a_streamed_file_carries_its_checksum_in_both_headers() {
        let b = base("streamed-crc");
        let root = b.join("kaynak");
        fs::create_dir_all(&root).unwrap();
        // compressible words, then bytes that do not compress: several ParDeflate blocks
        let mut data = Vec::new();
        while data.len() < 150_000 {
            data.extend_from_slice(format!("gökyüzü ışıl ışıl {} ", data.len() % 997).as_bytes());
        }
        data.extend((0..150_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8));
        fs::write(root.join("büyük.bin"), &data).unwrap();
        let crc = crc32fast::hash(&data);
        let u16_at = |a: &[u8], at: usize| u16::from_le_bytes(a[at..at + 2].try_into().unwrap()) as usize;
        let u32_at = |a: &[u8], at: usize| u32::from_le_bytes(a[at..at + 4].try_into().unwrap());
        for level in [0, 5] {
            let (arch, again) = (b.join(format!("s{level}.zip")), b.join(format!("s{level}-again.zip")));
            let (mut p, c) = (|_| {}, || false);
            write_at(&items(&root), &arch, level, &mut ctx(&mut p, &c), false).unwrap();
            write_at(&items(&root), &again, level, &mut ctx(&mut p, &c), false).unwrap();
            let a = fs::read(&arch).unwrap();
            if level == 0 {
                assert_eq!(a, fs::read(&again).unwrap(), "stored: the same archive twice");
            }
            let method = if level == 0 { STORED } else { DEFLATE };
            // the big file's local header: the one whose name ends in büyük.bin
            let local = (0..a.len() - 4)
                .filter(|&i| a[i..i + 4] == [0x50, 0x4b, 3, 4])
                .find(|&i| i + 30 <= a.len() && a.get(i + 30..i + 30 + u16_at(&a, i + 26)).is_some_and(|n| n.ends_with("büyük.bin".as_bytes())))
                .unwrap();
            assert_eq!(u16_at(&a, local + 8), method as usize, "level {level}: local method");
            assert_eq!(u32_at(&a, local + 14), crc, "level {level}: local checksum");
            let central = (0..a.len() - 4)
                .filter(|&i| a[i..i + 4] == [0x50, 0x4b, 1, 2])
                .find(|&i| i + 46 <= a.len() && a.get(i + 46..i + 46 + u16_at(&a, i + 28)).is_some_and(|n| n.ends_with("büyük.bin".as_bytes())))
                .unwrap();
            assert_eq!(u16_at(&a, central + 10), method as usize, "level {level}: central method");
            assert_eq!(u32_at(&a, central + 16), crc, "level {level}: central checksum");
            assert_eq!(u32_at(&a, central + 24) as usize, data.len(), "level {level}: central size");
            // and it reads back whole, which checks the checksum again on the way out
            let mut za = zip::ZipArchive::new(io::Cursor::new(&a)).unwrap();
            let mut f = za.by_name("kaynak/büyük.bin").unwrap();
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            assert_eq!(got, data, "level {level}");
        }
        let _ = fs::remove_dir_all(&b);
    }

    #[test]
    fn zip64_records_are_readable() {
        let b = base("z64");
        let root = b.join("kaynak");
        tree(&root);
        let arch = b.join("z64.zip");
        let (mut p, c) = (|_| {}, || false);
        write_at(&items(&root), &arch, 6, &mut ctx(&mut p, &c), true).unwrap();
        check(&arch, &root);
        let _ = fs::remove_dir_all(&b);
    }

    #[test]
    fn cancel_stops_cleanly() {
        let b = base("cancel");
        let root = b.join("kaynak");
        tree(&root);
        let arch = b.join("c.zip");
        let n = std::cell::Cell::new(0);
        let (mut p, c) = (|_| {}, || {
            n.set(n.get() + 1);
            n.get() > 20
        });
        let mut cx = ctx(&mut p, &c);
        assert!(write_at(&items(&root), &arch, 6, &mut cx, false).is_err());
        assert!(cx.was_cancelled);
        let _ = fs::remove_dir_all(&b);
    }

    /// The listed size only sizes the read buffer: a file that grew, shrank or emptied
    /// since it was listed, and one exactly at the in-memory limit, write the same zip
    /// as they do with their true sizes listed.
    #[test]
    fn the_zip_is_the_same_when_a_listed_size_is_stale() {
        let b = base("stale-size");
        let root = b.join("kaynak");
        fs::create_dir_all(&root).unwrap();
        let pattern = |n: usize| -> Vec<u8> { (0..n).map(|i| (i % 251) as u8).collect() };
        // (file, bytes on disk, size as listed)
        let files: [(&str, Vec<u8>, u64); 4] = [
            ("grew.bin", pattern(50_000), 4),
            ("shrank.bin", pattern(10), 60_000),
            ("empty.bin", Vec::new(), 100),
            ("at-limit.bin", pattern(IN_MEMORY as usize), IN_MEMORY),
        ];
        for (name, bytes, _) in &files {
            fs::write(root.join(name), bytes).unwrap();
        }
        let listed = |stale: bool| -> Vec<Item> {
            files
                .iter()
                .map(|(name, bytes, size)| Item {
                    path: root.join(name),
                    name: format!("kaynak/{name}"),
                    is_dir: false,
                    size: if stale { *size } else { bytes.len() as u64 },
                    mtime: None,
                    mode: 0,
                })
                .collect()
        };
        let (stale_arch, true_arch) = (b.join("stale.zip"), b.join("true.zip"));
        let (mut p, c) = (|_| {}, || false);
        write_at(&listed(true), &stale_arch, 6, &mut ctx(&mut p, &c), false).unwrap();
        write_at(&listed(false), &true_arch, 6, &mut ctx(&mut p, &c), false).unwrap();
        assert_eq!(fs::read(&stale_arch).unwrap(), fs::read(&true_arch).unwrap(), "a stale listed size changed the zip");
        let _ = fs::remove_dir_all(&b);
    }

    const PW: &str = "gizli şifre ✓";

    /// [`write_aes`] into `arch` itself.
    fn write_aes_at(items: &[Item], arch: &Path, level: u32, cx: &mut CompressCtx) -> Result<()> {
        write_aes(items, &mut crate::Part::One(crate::create_part(arch).unwrap(), arch.to_path_buf()), level, PW, cx)
    }

    /// The zip crate writing every entry itself, one after the other.
    fn write_aes_alone(items: &[Item], arch: &Path, level: u32) {
        let (mut p, c) = (|_| {}, || false);
        let mut cx = ctx(&mut p, &c);
        let mut zw = zip::ZipWriter::new(BufWriter::new(fs::File::create(arch).unwrap()));
        for item in items {
            crate::zip_put(&mut zw, item, level, Some(PW.as_bytes()), &mut cx).unwrap();
        }
        zw.finish().unwrap().flush().unwrap();
    }

    /// The archive is the zip crate's own, byte for byte, but for each entry's salted data.
    #[test]
    fn aes_is_what_the_zip_crate_writes_alone() {
        let b = base("aes-same");
        let root = b.join("kaynak");
        tree(&root);
        // incompressible and under the test threshold: sealed on the pool
        let rnd: Vec<u8> = (0..100_000u32).map(|i| (i.wrapping_mul(2246822519).rotate_left(13) >> 7) as u8).collect();
        fs::write(root.join("rastgele küçük.bin"), &rnd[..40_000]).unwrap();
        // over it, streamed between sealed files
        fs::write(root.join("zz büyük.bin"), &rnd).unwrap();
        let items = items(&root);
        let z = items.iter().position(|i| i.name.ends_with("zz büyük.bin")).unwrap();
        assert!(!items[z - 1].is_dir && !items[z + 1].is_dir);
        for level in [0, 5, 9] {
            let (ours, alone) = (b.join(format!("p{level}.zip")), b.join(format!("s{level}.zip")));
            let (mut p, c) = (|_| {}, || false);
            write_aes_at(&items, &ours, level, &mut ctx(&mut p, &c)).unwrap();
            write_aes_alone(&items, &alone, level);
            let (x, y) = (fs::read(&ours).unwrap(), fs::read(&alone).unwrap());
            assert_eq!(x.len(), y.len(), "level {level}");
            let mut zx = zip::ZipArchive::new(io::Cursor::new(&x)).unwrap();
            let mut zy = zip::ZipArchive::new(io::Cursor::new(&y)).unwrap();
            assert_eq!(zx.len(), items.len());
            let (mut mx, mut my) = (x.clone(), y.clone());
            let mut salts = std::collections::HashSet::new();
            for i in 0..zx.len() {
                let (fx, fy) = (zx.by_index_raw(i).unwrap(), zy.by_index_raw(i).unwrap());
                let at = |f: &zip::read::ZipFile<_>| (f.name_raw().to_vec(), f.header_start(), f.data_start(), f.compressed_size());
                assert_eq!(at(&fx), at(&fy), "level {level}, #{i}");
                let (s, n) = (fx.data_start().unwrap() as usize, fx.compressed_size() as usize);
                if fx.encrypted() {
                    assert!(salts.insert(x[s..s + 16].to_vec()), "level {level}: salt used twice");
                    assert_ne!(x[s..s + 16], y[s..s + 16]);
                }
                mx[s..s + n].fill(0);
                my[s..s + n].fill(0);
            }
            assert_eq!(salts.len(), 205, "level {level}");
            let first = mx.iter().zip(&my).position(|(a, b)| a != b);
            assert_eq!(first, None, "level {level}: headers differ");
        }
        let _ = fs::remove_dir_all(&b);
    }

    /// Both readers open every file with the password and none with a wrong one.
    #[test]
    fn aes_reads_back_with_both_readers() {
        use zip::HasZipMetadata;
        let b = base("aes-read");
        let root = b.join("kaynak");
        tree(&root);
        let items = items(&root);
        let (arch, plain) = (b.join("p.zip"), b.join("a.zip"));
        let (mut p, c) = (|_| {}, || false);
        write_aes_at(&items, &arch, 5, &mut ctx(&mut p, &c)).unwrap();
        write_at(&items, &plain, 5, &mut ctx(&mut p, &c), false).unwrap();
        let names = |a: &Path| {
            let mut z = zip::ZipArchive::new(fs::File::open(a).unwrap()).unwrap();
            (0..z.len()).map(|i| z.by_index_raw(i).unwrap().name().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(&arch), names(&plain));

        let mut za = zip::ZipArchive::new(fs::File::open(&arch).unwrap()).unwrap();
        let mut files = 0;
        for i in 0..za.len() {
            let mut f = za.by_index_decrypt(i, PW.as_bytes()).unwrap();
            let name = f.name().unwrap().to_string();
            let on_disk = root.parent().unwrap().join(name.trim_end_matches('/'));
            if f.is_dir() {
                assert!(on_disk.is_dir(), "{name}");
                continue;
            }
            assert_eq!(f.get_metadata().aes_settings().map(|a| a.0), Some(zip::AesMode::Aes256), "{name}");
            let mut got = Vec::new();
            f.read_to_end(&mut got).unwrap();
            assert_eq!(got, fs::read(&on_disk).unwrap(), "{name}");
            files += 1;
        }
        assert_eq!(files, 203);
        for i in 0..za.len() {
            // the 2-byte check value can pass a wrong password by chance; the MAC then fails
            if let Ok(mut f) = za.by_index_decrypt(i, "gizli şifre".as_bytes()) {
                assert!(f.is_dir() || f.read_to_end(&mut Vec::new()).is_err(), "#{i}");
            }
        }

        let opts = |p: &str| crate::Options { password: Some(p.to_owned().into()), ..Default::default() };
        let e = crate::check_password(&arch, &opts("gizli şifre")).unwrap_err();
        assert_eq!(e.downcast_ref::<crate::PasswordError>(), Some(&crate::PasswordError::Wrong));
        let out = b.join("out");
        assert!(crate::extract_with(&arch, &out, &opts("gizli şifre"), &mut |_| {}, &|| false).is_err());
        crate::check_password(&arch, &opts(PW)).unwrap();
        let listed = crate::list_with(&arch, &opts(PW)).unwrap();
        assert_eq!(listed.len(), items.len());
        assert!(listed.iter().all(|e| e.encrypted != e.is_dir), "{listed:?}");
        let st = crate::extract_with(&arch, &out, &opts(PW), &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.files, 203);
        for item in items.iter().filter(|i| !i.is_dir) {
            assert_eq!(fs::read(out.join(&item.name)).unwrap(), fs::read(&item.path).unwrap(), "{}", item.name);
        }
        assert!(out.join("kaynak/alt klasör/boş").is_dir());
        let _ = fs::remove_dir_all(&b);
    }

    #[test]
    fn aes_cancel_stops_cleanly() {
        let b = base("aes-cancel");
        let root = b.join("kaynak");
        tree(&root);
        let arch = b.join("c.zip");
        let n = std::cell::Cell::new(0);
        let (mut p, c) = (|_| {}, || {
            n.set(n.get() + 1);
            n.get() > 20
        });
        let mut cx = ctx(&mut p, &c);
        assert!(write_aes_at(&items(&root), &arch, 6, &mut cx).is_err());
        assert!(cx.was_cancelled);
        let _ = fs::remove_dir_all(&b);
    }

    /// A file over 4 GiB (ZIP64) with small ones after it, past 4 GiB in the archive.
    #[test]
    #[ignore = "writes a 4 GiB archive"]
    fn aes_zip64_past_4_gib() {
        let b = base("aes-z64");
        let root = b.join("kaynak");
        fs::create_dir_all(root.join("sonra")).unwrap();
        // zeros without writing them: NTFS reads past a file's written data as zeros
        let big = (4u64 << 30) + 12_345;
        fs::File::create(root.join("büyük.bin")).unwrap().set_len(big).unwrap();
        for i in 0..20 {
            fs::write(root.join(format!("sonra/f{i:02}.txt")), format!("satır {i}\n").repeat(i + 1)).unwrap();
        }
        let items = items(&root);
        let arch = b.join("z64.zip");
        let (mut p, c) = (|_| {}, || false);
        write_aes_at(&items, &arch, 0, &mut ctx(&mut p, &c)).unwrap();
        assert!(fs::metadata(&arch).unwrap().len() > 4 << 30);

        let mut za = zip::ZipArchive::new(fs::File::open(&arch).unwrap()).unwrap();
        assert_eq!(za.len(), items.len());
        for item in items.iter().filter(|i| !i.is_dir) {
            let mut f = za.by_name_decrypt(&item.name, PW.as_bytes()).unwrap();
            if item.size == big {
                assert_eq!(f.size(), big);
                // to the end, where the CRC and the MAC are checked
                assert_eq!(io::copy(&mut f, &mut io::sink()).unwrap(), big);
            } else {
                assert!(f.header_start() > 4 << 30, "{}", item.name);
                let mut got = Vec::new();
                f.read_to_end(&mut got).unwrap();
                assert_eq!(got, fs::read(&item.path).unwrap(), "{}", item.name);
            }
        }
        let opts = crate::Options { password: Some(PW.to_owned().into()), only: vec!["kaynak/sonra".into()], ..Default::default() };
        let out = b.join("out");
        let st = crate::extract_with(&arch, &out, &opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.files, 20);
        for item in items.iter().filter(|i| !i.is_dir && i.size != big) {
            assert_eq!(fs::read(out.join(&item.name)).unwrap(), fs::read(&item.path).unwrap(), "{}", item.name);
        }
        let _ = fs::remove_dir_all(&b);
    }
}
