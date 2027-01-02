//! Deflate on every core, as pigz does: the data is cut into [`BLOCK`]-byte blocks compressed in parallel, each primed with the
//! 32 KiB before it and ended with a sync flush. Joined in order they are one raw Deflate stream that any inflater reads.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use flate2::{Compress, Compression, FlushCompress, Status};

/// What one job compresses (less in tests, so a few hundred KB make several blocks); at least [`WINDOW`].
const BLOCK: usize = if cfg!(test) { 64 << 10 } else { 1 << 20 };
/// Deflate's window: how far back a match may reach.
const WINDOW: usize = 32 << 10;

struct Job {
    seq: u64,
    dict: Vec<u8>,
    data: Vec<u8>,
    last: bool,
}

type Done = (u64, io::Result<Vec<u8>>);

/// What went through a finished [`ParDeflate`].
pub(crate) struct Totals {
    pub size: u64,
    pub crc: u32,
}

/// The threads: they stop when the job channel closes, also when the writer is dropped half way.
struct Pool {
    jobs: Option<SyncSender<Job>>,
    workers: Vec<JoinHandle<()>>,
    done: Receiver<Done>,
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.jobs = None;
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// A writer that deflates what it is given on a pool of threads and writes the compressed stream to `out`, in order.
pub(crate) struct ParDeflate<W: Write> {
    out: W,
    block: Vec<u8>,
    /// The end of the last block sent: the next one's dictionary.
    tail: Vec<u8>,
    back: BTreeMap<u64, Vec<u8>>,
    sent: u64,
    written: u64,
    /// Blocks that may be out at once (sent and not written yet): the memory held.
    ahead: u64,
    crc: crc32fast::Hasher,
    size: u64,
    pool: Option<Pool>,
    level: u32,
    threads: usize,
}

impl<W: Write> ParDeflate<W> {
    /// `level` 0 (stored) to 9.
    pub(crate) fn new(out: W, level: u32) -> Self {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 32);
        Self {
            out,
            block: Vec::new(),
            tail: Vec::new(),
            back: BTreeMap::new(),
            sent: 0,
            written: 0,
            ahead: threads as u64 * 2,
            crc: crc32fast::Hasher::new(),
            size: 0,
            pool: None,
            level,
            threads,
        }
    }

    /// Starts the threads. A file under one block never needs them: it is compressed on the calling thread in `send`.
    fn start_pool(&mut self) {
        if self.pool.is_some() {
            return;
        }
        let (jobs, inbox) = mpsc::sync_channel::<Job>(self.threads);
        let inbox = Arc::new(Mutex::new(inbox));
        let (report, done) = mpsc::channel::<Done>();
        let level = self.level;
        let workers = (0..self.threads)
            .map(|_| {
                let (inbox, report) = (inbox.clone(), report.clone());
                std::thread::spawn(move || work(&inbox, &report, level))
            })
            .collect();
        self.pool = Some(Pool { jobs: Some(jobs), workers, done });
    }

    /// Hands the block being filled to the pool and writes what is back.
    fn send(&mut self, last: bool) -> io::Result<()> {
        let data = std::mem::replace(&mut self.block, if last { Vec::new() } else { Vec::with_capacity(BLOCK) });
        let dict = std::mem::replace(&mut self.tail, data[data.len().saturating_sub(WINDOW)..].to_vec());
        if last && self.sent == 0 && self.pool.is_none() {
            // one block in all: the same block cut and flush rules, on this thread, no pool started
            let mut c = Compress::new(Compression::new(self.level.min(9)), false);
            let packed = deflate_block(&mut c, &Job { seq: 0, dict, data, last: true })?;
            self.out.write_all(&packed)?;
            self.sent = 1;
            self.written = 1;
            return Ok(());
        }
        self.start_pool();
        let jobs = self.pool.as_ref().and_then(|p| p.jobs.as_ref()).ok_or_else(stopped)?;
        jobs.send(Job { seq: self.sent, dict, data, last }).map_err(|_| stopped())?;
        self.sent += 1;
        self.write_back(false)
    }

    /// Writes the blocks that are back, in order. Waits for more while too many are out, and with `all` until every one is in.
    fn write_back(&mut self, all: bool) -> io::Result<()> {
        let Some(pool) = &self.pool else { return Ok(()) };
        loop {
            while let Ok((seq, r)) = pool.done.try_recv() {
                self.back.insert(seq, r?);
            }
            while let Some(packed) = self.back.remove(&self.written) {
                self.out.write_all(&packed)?;
                self.written += 1;
            }
            let out = self.sent - self.written;
            if out == 0 || (!all && out < self.ahead) {
                return Ok(());
            }
            let (seq, r) = pool.done.recv().map_err(|_| stopped())?;
            self.back.insert(seq, r?);
        }
    }

    /// Compresses the rest, ends the stream and gives the writer back, with what went in.
    pub(crate) fn finish(mut self) -> io::Result<(W, Totals)> {
        self.send(true)?;
        self.write_back(true)?;
        let totals = Totals { size: self.size, crc: self.crc.clone().finalize() };
        let ParDeflate { out, pool, .. } = self;
        drop(pool);
        Ok((out, totals))
    }
}

impl<W: Write> Write for ParDeflate<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(BLOCK - self.block.len());
        self.block.extend_from_slice(&buf[..n]);
        self.crc.update(&buf[..n]);
        self.size += n as u64;
        if self.block.len() == BLOCK {
            self.send(false)?;
        }
        Ok(n)
    }

    /// Passes on what is compressed so far. The block being filled stays: cutting it here would only make the stream bigger.
    fn flush(&mut self) -> io::Result<()> {
        self.write_back(false)?;
        self.out.flush()
    }
}

fn stopped() -> io::Error {
    io::Error::other("the compression threads stopped")
}

fn work(inbox: &Mutex<Receiver<Job>>, report: &Sender<Done>, level: u32) {
    let mut c = Compress::new(Compression::new(level.min(9)), false);
    loop {
        let job = inbox.lock().unwrap_or_else(|e| e.into_inner()).recv();
        let Ok(job) = job else { return };
        let r = deflate_block(&mut c, &job);
        if report.send((job.seq, r)).is_err() {
            return;
        }
    }
}

/// One block, raw Deflate: primed with `dict`, ended with a sync flush, or finished when it is the last.
fn deflate_block(c: &mut Compress, job: &Job) -> io::Result<Vec<u8>> {
    c.reset();
    if !job.dict.is_empty() {
        c.set_dictionary(&job.dict).map_err(io::Error::other)?;
    }
    let flush = if job.last { FlushCompress::Finish } else { FlushCompress::Sync };
    let mut out = Vec::with_capacity(job.data.len() / 2 + 4096);
    let start = c.total_in();
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(out.capacity().max(4096));
        }
        let taken = (c.total_in() - start) as usize;
        let status = c.compress_vec(&job.data[taken..], &mut out, flush).map_err(io::Error::other)?;
        let all_in = (c.total_in() - start) as usize == job.data.len();
        match status {
            Status::StreamEnd => return Ok(out),
            // (a sync flush is complete once all the input is in and the output did not use all the room it had: zlib's rule)
            _ if !job.last && all_in && out.len() < out.capacity() => return Ok(out),
            _ => {}
        }
    }
}

/// A gzip file of one member, as `flate2::write::GzEncoder` writes it (same header), deflated by [`ParDeflate`].
pub(crate) struct ParGz<W: Write>(ParDeflate<W>);

impl<W: Write> ParGz<W> {
    pub(crate) fn new(mut out: W, level: u32) -> io::Result<Self> {
        // magic, Deflate, no flags, no time, the level's XFL, system unknown (255)
        let xfl = if level >= 9 { 2 } else if level <= 1 { 4 } else { 0 };
        out.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, xfl, 255])?;
        Ok(Self(ParDeflate::new(out, level)))
    }

    /// Ends the stream with its CRC-32 and size, and gives the writer back.
    pub(crate) fn finish(self) -> io::Result<W> {
        let (mut out, t) = self.0.finish()?;
        out.write_all(&t.crc.to_le_bytes())?;
        out.write_all(&(t.size as u32).to_le_bytes())?;
        Ok(out)
    }
}

impl<W: Write> Write for ParGz<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// Text that compresses, with repeats that cross the blocks' edges (the dictionary's work), then bytes that do not.
    fn sample(len: usize) -> Vec<u8> {
        let words = ["gökyüzü ", "ışıl ", "ışıl ", "deniz ", "kıyı ", "rüzgâr\n", "dalga "];
        let mut v = Vec::with_capacity(len);
        let mut i = 0u32;
        while v.len() < len / 2 {
            v.extend_from_slice(words[i as usize % words.len()].as_bytes());
            v.extend_from_slice(format!("{} ", i % 997).as_bytes());
            i += 1;
        }
        while v.len() < len {
            v.push((i.wrapping_mul(2654435761) >> 13) as u8);
            i = i.wrapping_add(1);
        }
        v.truncate(len);
        v
    }

    fn deflate_all(data: &[u8], level: u32, chunk: usize) -> (Vec<u8>, Totals) {
        let mut w = ParDeflate::new(Vec::new(), level);
        for part in data.chunks(chunk.max(1)) {
            w.write_all(part).unwrap();
        }
        w.finish().unwrap()
    }

    #[test]
    fn any_inflater_reads_the_blocks_as_one_stream() {
        // empty, under a block, on a block's edge and either side of it, several blocks
        for len in [0, 1, 5_000, BLOCK - 1, BLOCK, BLOCK + 1, 3 * BLOCK, 5 * BLOCK + 12_345] {
            let data = sample(len);
            for level in [0, 1, 6, 9] {
                // (written in odd pieces, as tar writes: headers of 512 bytes, file data in other sizes)
                let (packed, t) = deflate_all(&data, level, 7_919);
                let mut got = Vec::new();
                flate2::read::DeflateDecoder::new(&packed[..]).read_to_end(&mut got).unwrap();
                assert!(got == data, "len {len} level {level}");
                assert_eq!((t.size, t.crc), (len as u64, crc32fast::hash(&data)), "len {len} level {level}");
            }
        }
    }

    #[test]
    fn the_blocks_lose_almost_nothing_against_one_encoder() {
        let data = sample(8 * BLOCK);
        let (par, _) = deflate_all(&data, 6, 65_536);
        let mut one = flate2::write::DeflateEncoder::new(Vec::new(), Compression::new(6));
        one.write_all(&data).unwrap();
        let one = one.finish().unwrap();
        // the dictionary keeps matches across the edges
        assert!(par.len() as f64 <= one.len() as f64 * 1.01 + 64.0, "{} vs {}", par.len(), one.len());
    }

    #[test]
    fn a_gzip_file_reads_back_with_its_checksum() {
        let data = sample(2 * BLOCK + 99);
        let mut gz = ParGz::new(Vec::new(), 6).unwrap();
        gz.write_all(&data).unwrap();
        let file = gz.finish().unwrap();
        // the same header as flate2's encoder
        let flate = flate2::write::GzEncoder::new(Vec::new(), Compression::new(6));
        assert_eq!(file[..10], flate.finish().unwrap()[..10]);
        // GzDecoder checks the CRC-32 and the size in the trailer
        let mut got = Vec::new();
        flate2::read::GzDecoder::new(&file[..]).read_to_end(&mut got).unwrap();
        assert!(got == data);
    }

    #[test]
    fn a_file_under_one_block_starts_no_pool() {
        let mut w = ParDeflate::new(Vec::new(), 6);
        w.write_all(&sample(5_000)).unwrap();
        assert!(w.pool.is_none(), "the pool started for a tiny file");
        let (packed, _) = w.finish().unwrap();
        let mut got = Vec::new();
        flate2::read::DeflateDecoder::new(&packed[..]).read_to_end(&mut got).unwrap();
        assert!(got == sample(5_000));
        // a full block starts it
        let mut w = ParDeflate::new(Vec::new(), 6);
        w.write_all(&sample(BLOCK)).unwrap();
        assert!(w.pool.is_some());
        w.finish().unwrap();
    }

    #[test]
    fn dropping_a_writer_half_way_stops_its_threads() {
        let mut w = ParDeflate::new(Vec::new(), 6);
        w.write_all(&sample(3 * BLOCK + 7)).unwrap();
        // (an error or a cancel drops the writer unfinished: this must return, not hang on the threads)
        drop(w);
    }
}
