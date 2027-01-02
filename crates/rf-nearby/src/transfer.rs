//! Sending, receiving and pairing over one QUIC connection each (see `proto`).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};

use crate::proto::{self, Answer, Done, FileHeader, Hello, Item, Outcome, PairConfirm, Purpose, SpeedReport};
use crate::{EstimateSource, Inner, Offer, SpeedResult, TransferResult, Visibility};

/// Files sent at once, each on its own stream.
const PARALLEL: usize = 4;
/// How many files are taken in at once, whatever the other side opens: each holds a thread and what the disk has not taken yet (many
/// small files to a slow disk held all of them in memory; reported privately).
const RECEIVING: usize = 16;
const CHUNK: usize = 1 << 20;
/// What the sender reads and the receiver writes at a time.
const BLOCK: usize = 4 << 20;
/// How long the other side may take to say yes to an offer or a pairing code.
const DECISION: Duration = Duration::from_secs(180);
const CONNECT: Duration = Duration::from_secs(6);
/// The suffix of a file being received: renamed away only once its BLAKE3 matches.
pub const PART: &str = ".ferrying";
/// A transfer that moved less than this tells nothing about the speed.
const SPEED_FROM_TRANSFER_MIN: u64 = 4 << 20;

// ------------------------------------------------------------------------------------------------------------------------- sending

/// Extracts a UTF-8 wire-protocol name component from a native OS name. Non-UTF-8 names cannot be
/// represented faithfully in UTF-8 JSON and fail rather than silently coercing to U+FFFD.
fn wire_name(os: &std::ffi::OsStr, path: &Path) -> anyhow::Result<String> {
    os.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} has a name that is not valid UTF-8 and cannot be sent over Ferry", path.display()))
}

/// The offer's items for `paths`: files as they are, folders walked (an empty folder is an item of its own). Blocking.
pub fn collect(paths: &[PathBuf]) -> anyhow::Result<(Vec<Item>, Vec<Option<PathBuf>>)> {
    let mut items = Vec::new();
    let mut sources = Vec::new();
    // (two folders of one name from different places would become one on the other side)
    let mut used = std::collections::HashSet::new();
    for p in paths {
        let own_os = p.file_name().ok_or_else(|| anyhow!("{} has no name", p.display()))?;
        let own = wire_name(own_os, p)?;
        let name = std::iter::once(own.clone()).chain((2..).map(|n| numbered(&own, n))).find(|n| used.insert(folded(n))).unwrap_or(own);
        // (names go on the wire in NFC: macOS hands out NFD, the others expect NFC; each name is put in NFC once, here and in `walk`)
        use unicode_normalization::UnicodeNormalization as _;
        walk(p, name.nfc().collect(), &mut items, &mut sources)?;
    }
    anyhow::ensure!(!items.is_empty() || paths.is_empty(), "there is no file to send");
    Ok((items, sources))
}

/// `rel` is already in NFC (see `collect`); a child's own name is put in NFC once and added after a slash, which no
/// composition crosses, so the whole path is the NFC of what the old code built and normalised again at every level.
fn walk(path: &Path, rel: String, items: &mut Vec<Item>, sources: &mut Vec<Option<PathBuf>>) -> anyhow::Result<()> {
    use unicode_normalization::UnicodeNormalization as _;
    // (a link is sent as a link, never followed: a bundle's links must arrive as links, and following one could send half the disk)
    let meta = std::fs::symlink_metadata(path).with_context(|| format!("cannot read {}", path.display()))?;
    let mtime = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path)?
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("{} points to a target that is not valid UTF-8 and cannot be sent over Ferry", path.display()))?
            .replace('\\', "/");
        items.push(Item { path: rel, link: Some(target), mtime, ..Default::default() });
        sources.push(None);
    } else if meta.is_dir() {
        // (the Mac keeps a folder's own icon in a file named "Icon" and a carriage return, which the other side refuses with everything
        // else in the offer. The picture is in the file's resource fork, which is not sent, so nothing is lost: issue #8544)
        // (an entry that cannot be read is an error: left out, the folder arrived without it and both sides called it complete)
        let mut children: Vec<_> = std::fs::read_dir(path).and_then(|d| d.collect::<std::io::Result<_>>()).with_context(|| format!("cannot read {}", path.display()))?;
        children.retain(|e: &std::fs::DirEntry| e.file_name() != "Icon\r");
        children.sort_by_key(|e| e.file_name());
        if children.is_empty() {
            items.push(Item { path: rel.clone(), dir: true, mtime, ..Default::default() });
            sources.push(None);
        }
        for c in children {
            let child_path = c.path();
            let child_name = wire_name(&c.file_name(), &child_path)?;
            let child_rel = format!("{rel}/{}", child_name.nfc().collect::<String>());
            walk(&child_path, child_rel, items, sources)?;
        }
    } else if meta.is_file() {
        items.push(Item { path: rel, size: meta.len(), mode: mode_of(&meta), mtime, ..Default::default() });
        sources.push(Some(path.to_path_buf()));
    } else {
        // (reading a pipe waits for a program to write to it, and a socket cannot be opened at all: neither is a file to send)
        log::info!("nearby: {} is no file; left out", path.display());
    }
    Ok(())
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(_: &std::fs::Metadata) -> Option<u32> {
    None
}

/// How long a device just found may take to announce an address this endpoint can reach (a Mac's IPv4 record can come seconds
/// after its IPv6 one).
const ADDRESS_WAIT: Duration = Duration::from_secs(10);

/// Connects to a device at one of `addrs`; with none (the device has announced no reachable address yet) it waits up to
/// [`ADDRESS_WAIT`] for discovery to bring one.
pub async fn connect(inner: &Inner, addrs: &[SocketAddr], peer_id: &str) -> anyhow::Result<quinn::Connection> {
    let mut addrs = addrs.to_vec();
    if addrs.is_empty() && !peer_id.is_empty() {
        let until = tokio::time::Instant::now() + ADDRESS_WAIT;
        while addrs.is_empty() && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(250)).await;
            addrs = inner.addrs_of(peer_id).unwrap_or_default();
        }
    }
    let mut last = anyhow!("the device has announced no address this computer can reach");
    for addr in &addrs {
        let attempt = async {
            let connecting = inner.endpoint.connect_with(inner.client.clone(), *addr, "rustyfiles")?;
            anyhow::Ok(connecting.await?)
        };
        match tokio::time::timeout(CONNECT, attempt).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => last = e,
            Err(_) => last = anyhow!("{addr} did not answer"),
        }
    }
    Err(last)
}

pub async fn send(inner: Arc<Inner>, tid: u64, addrs: Vec<SocketAddr>, peer_id: String, paths: Vec<PathBuf>) -> TransferResult {
    let r = send_inner(&inner, tid, &addrs, &peer_id, paths).await;
    let result = result_of(&inner, tid, r.map(|_| Vec::new()));
    inner.forget_transfer(tid);
    result
}

async fn send_inner(inner: &Arc<Inner>, tid: u64, addrs: &[SocketAddr], peer_id: &str, paths: Vec<PathBuf>) -> anyhow::Result<()> {
    let (items, sources) = tokio::task::spawn_blocking(move || collect(&paths)).await??;
    let conn = connect(inner, addrs, peer_id).await?;
    let fp = crate::tls::peer_fingerprint(&conn).ok_or_else(|| anyhow!("the device showed no certificate"))?;
    // (the device must be the one that was chosen: its certificate proves its id)
    if !peer_id.is_empty() && crate::identity::id_of(&fp) != peer_id {
        conn.close(0u32.into(), b"wrong device");
        bail!("another device answered at that address");
    }
    inner.track(tid, conn.clone());
    let (mut ctl_send, mut ctl_recv) = conn.open_bi().await?;
    let hello = Hello { proto: proto::PROTOCOL, id: inner.me.id.clone(), name: inner.cfg.name.clone(), os: inner.cfg.os.clone(), purpose: Purpose::Send { items: items.clone() } };
    proto::write_frame(&mut ctl_send, &hello).await?;
    let answer: Answer = tokio::time::timeout(DECISION, proto::read_frame(&mut ctl_recv)).await.map_err(|_| anyhow!("no answer from the device"))??;
    if !answer.accept {
        bail!("{}", answer.reason.unwrap_or_else(|| "the device declined".into()));
    }
    let total: u64 = items.iter().map(|i| i.size).sum();
    let resumed = answer.resume.iter().sum::<u64>().min(total);
    let done = Arc::new(AtomicU64::new(resumed));
    let ticker = progress_ticker(inner.clone(), tid, done.clone(), total);
    let started = std::time::Instant::now();

    let sem = Arc::new(tokio::sync::Semaphore::new(PARALLEL));
    let mut tasks = Vec::new();
    for (index, (item, source)) in items.iter().zip(&sources).enumerate() {
        let Some(source) = source.clone() else { continue };
        let offset = answer.resume.get(index).copied().unwrap_or(0).min(item.size);
        let (conn, sem, done, size) = (conn.clone(), sem.clone(), done.clone(), item.size);
        tasks.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await?;
            send_file(&conn, index as u32, &source, offset, size, &done).await
        }));
    }
    let mut hashes = vec![String::new(); items.len()];
    let mut file_i = sources.iter().enumerate().filter(|(_, s)| s.is_some()).map(|(i, _)| i);
    for t in tasks {
        let h = t.await??;
        if let Some(i) = file_i.next() {
            hashes[i] = h;
        }
    }
    drop(ticker);
    proto::write_frame(&mut ctl_send, &Done { hashes }).await?;
    // (the other side checks every file before it answers: give it time for a big transfer)
    let outcome: Outcome = tokio::time::timeout(Duration::from_secs(600), proto::read_frame(&mut ctl_recv)).await.map_err(|_| anyhow!("the device did not confirm"))??;
    let moved = total - resumed;
    if outcome.ok && moved >= SPEED_FROM_TRANSFER_MIN {
        inner.note_speed(&crate::identity::id_of(&fp), rate(moved, started.elapsed().as_micros() as u64), EstimateSource::Transfer, rtt_ms(&conn));
    }
    let _ = ctl_send.finish();
    conn.close(0u32.into(), b"done");
    inner.listener.progress(tid, total, total);
    if outcome.ok { Ok(()) } else { Err(anyhow!("{}", outcome.error.unwrap_or_else(|| "the device could not keep the files".into()))) }
}

/// Sends one file from `offset` on a stream of its own; returns its BLAKE3 (of the whole file).
/// Sends one file from `offset` on a stream of its own; returns its BLAKE3 (of the whole file). The file is read and hashed on a thread
/// of its own in big blocks, a few ahead of the network: reading it through the runtime a megabyte at a time cost a fifth of the speed.
/// Only the first `size` bytes are sent, what the offer said: a log that grew since then ended the whole transfer.
async fn send_file(conn: &quinn::Connection, index: u32, path: &Path, offset: u64, size: u64, done: &AtomicU64) -> anyhow::Result<String> {
    let mut stream = conn.open_uni().await?;
    proto::write_frame(&mut stream, &FileHeader { index, offset }).await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    let (back_tx, back_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let path = path.to_path_buf();
    let reader = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        use std::io::Read as _;
        let mut file = std::fs::File::open(&path).with_context(|| format!("cannot open {}", path.display()))?;
        let mut hasher = blake3::Hasher::new();
        // (the part the other side already has still counts in the hash)
        if offset > 0 {
            let mut head = (&mut file).take(offset);
            let mut buf = vec![0u8; BLOCK];
            loop {
                let n = head.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
        }
        let mut file = file.take(size - offset);
        loop {
            // buffers the sender has finished with come back, already at full length, so they are
            // neither allocated nor zeroed again
            let mut buf = back_rx.try_recv().unwrap_or_default();
            buf.resize(BLOCK, 0);
            let n = read_full(&mut file, &mut buf)?;
            if n == 0 {
                break;
            }
            buf.truncate(n);
            hasher.update(&buf);
            if tx.blocking_send(buf).is_err() {
                // (the sending side gave up: its error is the one that counts)
                break;
            }
        }
        Ok(hasher.finalize().to_hex().to_string())
    });
    while let Some(buf) = rx.recv().await {
        stream.write_all(&buf).await?;
        done.fetch_add(buf.len() as u64, Ordering::Relaxed);
        let _ = back_tx.send(buf);
    }
    let hash = reader.await??;
    stream.finish()?;
    Ok(hash)
}

/// Reads until `buf` is full or the file ends.
fn read_full(file: &mut impl std::io::Read, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

/// Ends the progress reports when it is dropped: also when the transfer fails or is cancelled half way, where a flag set at its end was
/// never reached and the task went on for as long as the program ran (issue 9433).
struct Ticker(Arc<AtomicBool>);

impl Drop for Ticker {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Reports `done / total` to the listener at most ten times a second, until the [`Ticker`] it returns is dropped.
fn progress_ticker(inner: Arc<Inner>, tid: u64, done: Arc<AtomicU64>, total: u64) -> Ticker {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    tokio::spawn(async move {
        let mut last = u64::MAX;
        while !s.load(Ordering::Relaxed) {
            let d = done.load(Ordering::Relaxed);
            if d != last {
                inner.listener.progress(tid, d, total);
                last = d;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    Ticker(stop)
}

fn result_of(inner: &Inner, tid: u64, r: anyhow::Result<Vec<String>>) -> TransferResult {
    let cancelled = inner.was_cancelled(tid);
    match r {
        Ok(paths) => TransferResult { ok: true, cancelled: false, error: None, paths },
        Err(e) => {
            log::warn!("nearby: transfer {tid}: {e:#}");
            TransferResult { ok: false, cancelled, error: (!cancelled).then(|| format!("{e:#}")), paths: Vec::new() }
        }
    }
}

// ------------------------------------------------------------------------------------------------------------------------- incoming

/// One incoming connection: its hello says whether it is an offer or a pairing.
pub async fn incoming(inner: Arc<Inner>, incoming: quinn::Incoming, before_hello: tokio::sync::OwnedSemaphorePermit) -> anyhow::Result<()> {
    let conn = incoming.await?;
    let fp = crate::tls::peer_fingerprint(&conn).ok_or_else(|| anyhow!("no certificate"))?;
    let (mut ctl_send, mut ctl_recv) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi()).await??;
    // the hello within a time too (a private security report: a peer that opened a stream and sent nothing kept the connection forever)
    let max = if inner.trusts(&fp) { proto::MAX_FRAME } else { proto::MAX_STRANGER_HELLO };
    let mut hello: Hello = tokio::time::timeout(Duration::from_secs(30), proto::read_frame_within(&mut ctl_recv, max)).await??;
    hello.name = proto::device_name(&hello.name);
    // one of the few connections that may be waiting for their hello at once (`lib.rs`): this one is past it
    drop(before_hello);
    if hello.proto != proto::PROTOCOL || hello.id != crate::identity::id_of(&fp) {
        conn.close(1u32.into(), b"bad hello");
        bail!("a peer sent a hello that does not match its certificate");
    }
    // (taken out, not copied: an offer can be large)
    match std::mem::replace(&mut hello.purpose, Purpose::Speed) {
        Purpose::Send { items } => {
            let tid = inner.next_id();
            inner.track(tid, conn.clone());
            let r = receive(&inner, tid, &conn, &mut ctl_send, &mut ctl_recv, &hello, &fp, items).await;
            let declined = matches!(&r, Err(e) if e.downcast_ref::<Declined>().is_some());
            let result = (!declined).then(|| result_of(&inner, tid, r));
            inner.forget_transfer(tid);
            if let Some(result) = result {
                inner.listener.finished(tid, result);
            }
            Ok(())
        }
        Purpose::Pair => pair(&inner, &conn, &mut ctl_send, &mut ctl_recv, &hello.id, &hello.name, &fp, false).await,
        Purpose::Speed => speed_serve(&inner, &conn, &mut ctl_send, &mut ctl_recv, &hello.id, &fp).await,
    }
}

/// The first part of every item's path, each once, in the offer's order. (With a set: looking through the list for every item took
/// hours for an offer made for it, on one of the few threads everything here runs on; reported privately.)
fn top_names(items: &[Item]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.iter().map(|i| i.path.split('/').next().unwrap_or_default()).filter(|top| seen.insert(*top)).map(String::from).collect()
}

/// An offer this side said no to (or the user did, or nobody answered): nothing to report as a failed transfer.
#[derive(Debug)]
struct Declined;
impl std::fmt::Display for Declined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("declined")
    }
}
impl std::error::Error for Declined {}

#[allow(clippy::too_many_arguments)]
async fn receive(
    inner: &Arc<Inner>,
    tid: u64,
    conn: &quinn::Connection,
    ctl_send: &mut quinn::SendStream,
    ctl_recv: &mut quinn::RecvStream,
    hello: &Hello,
    fp: &str,
    items: Vec<Item>,
) -> anyhow::Result<Vec<String>> {
    let decline = |reason: &str| Answer { accept: false, reason: Some(reason.to_string()), resume: Vec::new() };
    if items.iter().any(|i| proto::safe_parts(&i.path).is_none()) {
        proto::write_frame(ctl_send, &decline("a file name is not allowed")).await?;
        return Err(Declined.into());
    }
    // the sizes are the sender's numbers: a sum that wraps around showed a few KB in the offer for hundreds of GB (reported
    // privately)
    let Some(total) = items.iter().try_fold(0u64, |a, i| a.checked_add(i.size)) else {
        proto::write_frame(ctl_send, &decline("the sizes do not add up")).await?;
        return Err(Declined.into());
    };
    let trusted = inner.trusts(fp);
    if inner.visibility() == Visibility::Trusted && !trusted {
        proto::write_frame(ctl_send, &decline("the device only takes files from its trusted devices")).await?;
        return Err(Declined.into());
    }
    // the destination: a trusted device's files go straight to the inbox when the app says so; everything else is asked
    let names = top_names(&items);
    let dest = if trusted && inner.cfg.auto_accept_trusted {
        let offer = Offer {
            id: 0,
            transfer: tid,
            from_id: hello.id.clone(),
            from_name: hello.name.clone(),
            from_os: hello.os.clone(),
            trusted,
            names,
            file_count: items.iter().filter(|i| i.is_file()).count() as u64,
            total_bytes: total,
        };
        inner.listener.receiving(offer);
        Some(PathBuf::from(&inner.cfg.inbox))
    } else {
        let offer = Offer {
            id: inner.next_id(),
            transfer: tid,
            from_id: hello.id.clone(),
            from_name: hello.name.clone(),
            from_os: hello.os.clone(),
            trusted,
            names,
            file_count: items.iter().filter(|i| i.is_file()).count() as u64,
            total_bytes: total,
        };
        if !inner.begin_asking(&hello.id) {
            proto::write_frame(ctl_send, &decline("the device is busy with other offers")).await?;
            return Err(Declined.into());
        }
        let offer_id = offer.id;
        let rx = inner.ask(offer);
        let answer = tokio::time::timeout(DECISION, rx).await.ok().and_then(|r| r.ok()).flatten();
        inner.forget_offer(offer_id);
        inner.end_asking(&hello.id);
        answer
    };
    let Some(dest) = dest else {
        proto::write_frame(ctl_send, &decline("declined")).await?;
        return Err(Declined.into());
    };
    tokio::fs::create_dir_all(&dest).await.with_context(|| format!("cannot make {}", dest.display()))?;
    // planning asks the disk about every item (taken names, staging links, resume sizes): on a
    // blocking thread, so a large offer does not stall the runtime's two workers and the other
    // transfers and discovery on them
    let planning_dest = dest.clone();
    let sender = fp.to_string();
    let (items, targets, stages, resume, own, top_stages) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let dest = &planning_dest;
        let targets = targets(dest, &items);
        let own = OwnStages::take(dest, &targets, &sender);
        // everything is written at its staging path and takes its real name only once the whole transfer checks out
        let stages: Vec<PathBuf> = targets.iter().map(|t| staging(dest, t, &own.tag)).collect();
        // (the top-level staging folders, worked out once from the staging paths: a folder of 100,000 files has one of them,
        // and each used to be rebuilt and checked on disk again for every file in it)
        let mut top_stages: Vec<PathBuf> = Vec::new();
        let mut seen_tops: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for stage in &stages {
            let top = match stage.strip_prefix(dest).ok().and_then(|r| r.components().next()) {
                Some(first) => dest.join(first.as_os_str()),
                None => stage.clone(),
            };
            if seen_tops.insert(top.clone()) {
                top_stages.push(top);
            }
        }
        // (what an earlier attempt left there is a file or a folder of ours; a link in its place would be written through)
        for top in &top_stages {
            anyhow::ensure!(!std::fs::symlink_metadata(top).is_ok_and(|m| m.is_symlink()), "{} is a link", top.display());
        }
        let resume: Vec<u64> = items
            .iter()
            .zip(&stages)
            .map(|(i, s)| if !i.is_file() { 0 } else { std::fs::metadata(s).map(|m| m.len()).ok().filter(|&l| l <= i.size).unwrap_or(0) })
            .collect();
        Ok((items, targets, stages, resume, own, top_stages))
    })
    .await??;
    proto::write_frame(ctl_send, &Answer { accept: true, reason: None, resume: resume.clone() }).await?;
    let started = std::time::Instant::now();

    let done = Arc::new(AtomicU64::new(resume.iter().sum()));
    let ticker = progress_ticker(inner.clone(), tid, done.clone(), total);
    let files = items.iter().filter(|i| i.is_file()).count();
    let stages = Arc::new(stages);
    let sizes: Arc<Vec<u64>> = Arc::new(items.iter().map(|i| i.size).collect());
    let resume = Arc::new(resume);
    let is_file: Arc<Vec<bool>> = Arc::new(items.iter().map(|i| i.is_file()).collect());
    let room = Arc::new(tokio::sync::Semaphore::new(RECEIVING));
    // (the file indexes a stream has claimed: a second stream for one index is refused before it opens the staging
    // file, instead of both writing it and the transfer failing at the end with the resume state damaged)
    let claimed = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut tasks = Vec::new();
    for _ in 0..files {
        let place = room.clone().acquire_owned().await?;
        let mut stream = conn.accept_uni().await?;
        let is_file = is_file.clone();
        let claimed = claimed.clone();
        let (stages, sizes, resume, done) = (stages.clone(), sizes.clone(), resume.clone(), done.clone());
        tasks.push(tokio::spawn(async move {
            let _place = place;
            let header: FileHeader = proto::read_frame(&mut stream).await?;
            let index = header.index as usize;
            anyhow::ensure!(is_file.get(index) == Some(&true), "item {index} is no file");
            let stage = stages.get(index).ok_or_else(|| anyhow!("no item {index}"))?;
            // (a stream may start no later than what this side said it already has: a later start made the file that long
            // without its bytes being sent, and the sender can hash zeros as easily as anything; reported privately)
            anyhow::ensure!(header.offset <= resume[index] && header.offset <= sizes[index], "offset past what was asked for");
            anyhow::ensure!(claim(&claimed, index), "duplicate file index {index}");
            if let Some(dir) = stage.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            // the file is written, and hashed as it is written, on a thread of its own (the network hands over small pieces: one
            // trip to the runtime's file threads each cost a fifth of the speed, and hashing it all again at the end took minutes)
            let offset = header.offset;
            let (tx, mut rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(1024);
            let path = stage.clone();
            let writer = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
                use std::io::{Read as _, Seek as _, Write as _};
                let mut file = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&path)?;
                file.set_len(offset)?;
                let mut hasher = blake3::Hasher::new();
                // (what an earlier attempt left counts in the hash too)
                if offset > 0 {
                    let mut head = (&mut file).take(offset);
                    let mut buf = vec![0u8; BLOCK];
                    loop {
                        let n = head.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        hasher.update(&buf[..n]);
                    }
                }
                file.seek(std::io::SeekFrom::Start(offset))?;
                let mut out = std::io::BufWriter::with_capacity(BLOCK, file);
                while let Some(piece) = rx.blocking_recv() {
                    hasher.update(&piece);
                    out.write_all(&piece)?;
                }
                out.flush()?;
                Ok(hasher.finalize().to_hex().to_string())
            });
            let mut written = offset;
            while let Some(chunk) = stream.read_chunk(CHUNK, true).await? {
                written += chunk.bytes.len() as u64;
                anyhow::ensure!(written <= sizes[index], "more bytes than offered");
                let n = chunk.bytes.len() as u64;
                if tx.send(chunk.bytes).await.is_err() {
                    // (the writer stopped: its error is the one that counts)
                    break;
                }
                done.fetch_add(n, Ordering::Relaxed);
            }
            drop(tx);
            let hash = writer.await??;
            anyhow::Ok((index, (written, hash)))
        }));
    }
    let mut got_hashes = std::collections::HashMap::new();
    for t in tasks {
        let (index, received) = t.await??;
        anyhow::ensure!(got_hashes.insert(index, received).is_none(), "duplicate file index {index}");
    }
    drop(ticker);
    let Done { hashes } = proto::read_frame(ctl_recv).await?;
    anyhow::ensure!(hashes.len() == items.len(), "hash count mismatch");
    // every file is checked; a damaged one is thrown away, so the next attempt sends it again instead of going on from its end
    let mut failure = None;
    let mut keep: Vec<(PathBuf, Option<i64>, Option<u32>)> = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let stage = &stages[index];
        if item.dir {
            tokio::fs::create_dir_all(stage).await?;
            continue;
        }
        if !item.is_file() {
            continue;
        }
        let want = &hashes[index];
        let Some((written, got)) = got_hashes.get(&index) else {
            failure = Some(format!("{} missing", item.path));
            continue;
        };
        // If the file shrank while the offer was open, both sides have the same shorter bytes.
        // Count the part already here, too, before giving the file its final name.
        if *written != item.size || got != want {
            let _ = tokio::fs::remove_file(stage).await;
            failure = Some(format!("{} arrived damaged", item.path));
            continue;
        }
        keep.push((stage.clone(), item.mtime, item.mode));
    }
    // setting times and permission bits is disk work per file: off the runtime workers too
    tokio::task::spawn_blocking(move || {
        for (stage, mtime, mode) in &keep {
            keep_attributes(stage, *mtime, *mode);
        }
    })
    .await?;
    // links last: none exists while files are written, so no file can be written through one
    let mut tops: Vec<String> = Vec::new();
    if failure.is_none() {
        // (what an earlier attempt left under names this offer does not have is no part of it, and half a file at worst: issue #8541)
        let offered: std::collections::HashSet<String> = stages.iter().map(|s| folded(&s.to_string_lossy())).collect();
        let folders: std::collections::HashSet<PathBuf> = top_stages.iter().cloned().collect();
        tokio::task::spawn_blocking(move || folders.iter().for_each(|f| drop_leftovers(f, &offered))).await?;
        let links: std::collections::HashSet<String> = items.iter().filter(|i| i.link.is_some()).map(|i| folded(&i.path)).collect();
        for (index, item) in items.iter().enumerate() {
            if let Some(to) = &item.link {
                // (one that had to take another name because its own was taken is left out: the checks go by the names sent, and
                // another link could go through it by its new one; reported privately)
                if !kept_its_name(&targets[index], &item.path) {
                    log::warn!("nearby: the link {} has the name of another item; left out", item.path);
                    continue;
                }
                make_link(&stages[index], to, &item.path, &links);
            }
        }
        // then each top-level item takes its real name (a fresh one, if something took it meanwhile)
        // (one transfer names its items at a time: two that end together could find the same name free, and one replace the other's)
        static NAMING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _naming = NAMING.lock().await;
        let mut seen = std::collections::HashSet::new();
        for target in targets.iter() {
            let top = top_of(&dest, target);
            if !seen.insert(top.clone()) {
                continue;
            }
            let stage = staging(&dest, &top, &own.tag);
            if std::fs::symlink_metadata(&stage).is_err() {
                continue;
            }
            let name = top.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let to = dest.join(free_name(&dest, &name));
            if let Err(e) = rename_retrying(&stage, &to).await {
                failure = Some(format!("cannot name {}: {e}", to.display()));
                break;
            }
            tops.push(to.to_string_lossy().to_string());
        }
    }
    let outcome = Outcome { ok: failure.is_none(), error: failure.clone() };
    proto::write_frame(ctl_send, &outcome).await?;
    let moved = total.saturating_sub(resume.iter().sum());
    if failure.is_none() && moved >= SPEED_FROM_TRANSFER_MIN {
        inner.note_speed(&hello.id, rate(moved, started.elapsed().as_micros() as u64), EstimateSource::Transfer, rtt_ms(conn));
    }
    let _ = ctl_send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    inner.listener.progress(tid, total, total);
    if let Some(f) = failure {
        bail!(f);
    }
    Ok(tops)
}

/// Where each item goes under `dest`, each name as this platform can store it ([`proto::local_name`]). A top-level name that is
/// already taken there (by a finished file or folder, not by an unfinished `.ferrying`) gets " (2)", " (3)"... before its extension, and
/// so does an item whose path differs from an earlier one only in letter case (they would be one file on NTFS and APFS).
pub fn targets(dest: &Path, items: &[Item]) -> Vec<PathBuf> {
    // (the name a top-level item takes, by its lowercased name: one slot for a file of that name, one for a folder of it.
    // The lowercased name is kept with it, and the taken set holds paths relative to `dest` lowercased once, so planning a
    // folder of 100,000 files does not lowercase the destination and the shared prefix again for every file)
    let mut renamed: std::collections::HashMap<String, [Option<(String, String)>; 2]> = std::collections::HashMap::new();
    let mut lower_tops: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    items
        .iter()
        .map(|i| {
            let parts = proto::safe_parts(&i.path).unwrap_or_default();
            let top = parts.first().copied().unwrap_or_default();
            let top_lower = lower_tops.entry(top).or_insert_with(|| top.to_lowercase());
            let slot = usize::from(i.dir || parts.len() > 1);
            if renamed.get(top_lower.as_str()).is_none_or(|slots| slots[slot].is_none()) {
                // With docs already on disk, docs and docs (2) in one offer could both become docs (2) (#6654).
                // Reserve the folder as soon as its first child arrives, even if the offer lists only the children.
                let name = free_name_if(dest, &proto::local_name(top), |p| {
                    !taken.contains(&p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default())
                });
                let name_lower = name.to_lowercase();
                if parts.len() > 1 {
                    taken.insert(name_lower.clone());
                }
                renamed.entry(top_lower.clone()).or_default()[slot] = Some((name, name_lower));
            }
            let (top_new, top_new_lower) = renamed[top_lower.as_str()][slot].as_ref().unwrap();
            let mut p = dest.join(top_new.as_str());
            let mut rel_lower = top_new_lower.clone();
            rel_lower.reserve(i.path.len());
            for rest in parts.iter().skip(1) {
                let local = proto::local_name(rest);
                rel_lower.push('/');
                if local.is_ascii() {
                    rel_lower.extend(local.chars().map(|c| c.to_ascii_lowercase()));
                } else {
                    rel_lower.push_str(&local.to_lowercase());
                }
                p.push(local);
            }
            if taken.contains(&rel_lower) {
                // (an item whose path only differs in case from an earlier one: number its own name)
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let parent = p.parent().map(Path::to_path_buf).unwrap_or_default();
                let parent_lower = rel_lower.rsplit_once('/').map(|(before, _)| before.to_string());
                for n in 2.. {
                    let numbered_name = numbered(&name, n);
                    let candidate = parent.join(&numbered_name);
                    let candidate_lower = match &parent_lower {
                        Some(before) => format!("{before}/{}", numbered_name.to_lowercase()),
                        None => numbered_name.to_lowercase(),
                    };
                    if (parts.len() > 1 || !candidate.exists()) && taken.insert(candidate_lower) {
                        p = candidate;
                        break;
                    }
                }
            } else {
                taken.insert(rel_lower);
            }
            p
        })
        .collect()
}

fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    let end = format!(" ({n}){ext}");
    format!("{}{end}", cut_name(stem, MAX_NAME.saturating_sub(end.len())))
}

/// The bytes a name may have (Linux; Windows and the Mac count letters, and never allow fewer).
const MAX_NAME: usize = 255;

/// The first `bytes` bytes of a name at most, never cut inside a letter.
fn cut_name(name: &str, bytes: usize) -> &str {
    let mut end = name.len().min(bytes);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn free_name(dest: &Path, name: &str) -> String {
    free_name_if(dest, name, |_| true)
}

fn free_name_if(dest: &Path, name: &str, available: impl Fn(&Path) -> bool) -> String {
    // (a link that leads nowhere has its name all the same, and the file that arrives would take its place)
    let free = |name: &str| {
        let path = dest.join(name);
        available(&path) && std::fs::symlink_metadata(path).is_err()
    };
    if free(name) {
        return name.to_string();
    }
    (2..).map(|n| numbered(name, n)).find(|n| free(n)).unwrap_or_else(|| name.to_string())
}

/// A received file keeps the sender's modification time and, on Unix, its permission bits. Failures are only logged.
fn keep_attributes(target: &Path, mtime: Option<i64>, mode: Option<u32>) {
    if let Some(ms) = mtime
        && let Ok(f) = std::fs::OpenOptions::new().write(true).open(target)
    {
        // (the sender's number: one past what a time can hold was a panic, which ends the program; reported privately)
        let when = std::time::UNIX_EPOCH.checked_add(Duration::from_millis(ms.max(0) as u64));
        if let Some(Err(e)) = when.map(|w| f.set_modified(w)) {
            log::info!("nearby: cannot set the time of {}: {e}", target.display());
        }
    }
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(target, std::fs::Permissions::from_mode(mode & 0o777));
    }
}

/// A path as the Mac's file system compares it: letter case and the two ways to write an accented letter make no difference. (By the
/// letters alone, a link written the other way was not recognised and could be gone through; reported privately.)
fn folded(path: &str) -> String {
    if path.is_ascii() {
        return path.to_ascii_lowercase();
    }
    use unicode_normalization::UnicodeNormalization as _;
    path.nfc().collect::<String>().to_lowercase().nfc().collect()
}

/// Whether an item's own name at `target` is the one it was sent with. (A top-level name taken before the transfer changes for
/// everything under it alike, which moves nothing inside.)
fn kept_its_name(target: &Path, rel: &str) -> bool {
    let sent = rel.rsplit('/').next().unwrap_or_default();
    target.file_name().is_some_and(|n| n.to_string_lossy() == proto::local_name(sent))
}

/// Makes a received symbolic link, when its target stays inside the item it came with (a bundle's own links do); one that points
/// elsewhere, or absolutely, is left out. On Windows links are left out (making one needs a privilege most users don't have).
fn make_link(target: &Path, to: &str, rel: &str, links: &std::collections::HashSet<String>) {
    if !link_stays_inside_of(rel, to, links) {
        log::warn!("nearby: the link {rel} -> {to} points outside what was sent; left out");
        return;
    }
    #[cfg(unix)]
    {
        // (and on the disk: none of the folders the link is made in may be a link already, or it would be made wherever that
        // one points; `link_stays_inside_of` refuses that by the paths, this is the same rule against what is really there)
        let folders = rel.split('/').count().saturating_sub(1);
        if target.ancestors().skip(1).take(folders).any(|d| std::fs::symlink_metadata(d).is_ok_and(|m| m.file_type().is_symlink())) {
            log::warn!("nearby: the link {rel} would be made through another link; left out");
            return;
        }
        if let Some(dir) = target.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::os::unix::fs::symlink(to, target) {
            log::warn!("nearby: cannot make the link {}: {e}", target.display());
        }
    }
    #[cfg(not(unix))]
    log::info!("nearby: the link {rel} -> {to} was left out (links are not made on this platform); target {}", target.display());
}

/// Whether a link at `rel` (a path of the offer) pointing at `to` lands inside the top-level item it came with. A link sent on its
/// own (at the top level) never does: its target is outside what was sent.
#[cfg(test)]
pub fn link_stays_inside(rel: &str, to: &str) -> bool {
    link_stays_inside_of(rel, to, &std::collections::HashSet::new())
}

/// [`link_stays_inside`], with the paths of the transfer's other links (`links`): a target that goes THROUGH one of them is refused.
/// The check is on the text, and a link on the way can lead anywhere, so `a/link/../..` was let through although it resolved outside
/// (a private security report; macOS only, links are not made on Windows).
///
/// The link's own place counts the same way: a link whose folder runs through another link of the transfer would be made
/// wherever that one points, and its target followed from there (a private security report; macOS only).
pub fn link_stays_inside_of(rel: &str, to: &str, links: &std::collections::HashSet<String>) -> bool {
    if to.is_empty() || to.starts_with('/') || to.contains([':', '\\']) {
        return false;
    }
    let mut at: Vec<&str> = rel.split('/').collect();
    at.pop();
    if at.is_empty() {
        return false;
    }
    let is_link = |path: &str| links.contains(&folded(path));
    if (1..=at.len()).any(|n| is_link(&at[..n].join("/"))) {
        return false;
    }
    let parts: Vec<&str> = to.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    for (i, part) in parts.iter().enumerate() {
        match *part {
            ".." => {
                if at.len() <= 1 {
                    return false;
                }
                at.pop();
            }
            p => {
                at.push(p);
                // (a link on the way, not the last part: what lies after it is not where the text says;
                // case-insensitive match for APFS/HFS+ on macOS)
                if i + 1 < parts.len() {
                    if is_link(&at.join("/")) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

/// Claims file `index` for one stream. False when another stream already has it.
fn claim(claimed: &std::sync::Mutex<std::collections::HashSet<usize>>, index: usize) -> bool {
    claimed.lock().is_ok_and(|mut set| set.insert(index))
}

/// The staging paths of the transfers that run now.
static STAGES: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// The staging paths of one transfer, its own until it ends. They carry a mark of the sender: with the name alone, two devices that
/// sent a folder of one name wrote into the same place, and each deleted what was not in its own offer.
struct OwnStages {
    tag: String,
    tops: Vec<PathBuf>,
}

impl OwnStages {
    /// The same sender gets the same mark again, so a broken transfer goes on where it stopped; a second transfer of it that runs
    /// beside the first gets a number.
    fn take(dest: &Path, targets: &[PathBuf], sender: &str) -> Self {
        let mark = &blake3::hash(sender.as_bytes()).to_hex()[..8];
        let names: std::collections::BTreeSet<PathBuf> = targets.iter().map(|t| top_of(dest, t)).collect();
        let mut used = STAGES.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 1;
        loop {
            let tag = if n == 1 { format!(".{mark}") } else { format!(".{mark}-{n}") };
            // (folded: on NTFS and APFS two spellings of a name are one place)
            let tops: Vec<PathBuf> = names.iter().map(|t| PathBuf::from(folded(&staging(dest, t, &tag).to_string_lossy()))).collect();
            if tops.iter().all(|t| !used.contains(t)) {
                used.extend(tops.iter().cloned());
                return Self { tag, tops };
            }
            n += 1;
        }
    }
}

impl Drop for OwnStages {
    fn drop(&mut self) {
        let mut used = STAGES.lock().unwrap_or_else(|e| e.into_inner());
        for top in &self.tops {
            used.remove(top);
        }
    }
}

/// Where an item is written while it arrives: a top-level file as `<name><tag>.ferrying`, and everything of a top-level folder under
/// `<folder><tag>.ferrying/`. A broken transfer so leaves nothing that looks finished, and sending the same things again finds the
/// parts at the same place (the real name is still free) and goes on from there.
fn staging(dest: &Path, target: &Path, tag: &str) -> PathBuf {
    let rel = target.strip_prefix(dest).unwrap_or(target);
    let mut parts = rel.components();
    let Some(top) = parts.next() else { return part(target) };
    let mut name = top.as_os_str().to_owned();
    if name.len() + tag.len() + PART.len() > MAX_NAME {
        // (made shorter there, with a sum of the whole name so that two long ones that begin alike stay two)
        let whole = name.to_string_lossy().into_owned();
        let sum = blake3::hash(whole.as_bytes()).to_hex();
        name = cut_name(&whole, MAX_NAME - tag.len() - PART.len() - 9).into();
        name.push(format!("~{}", &sum[..8]));
    }
    name.push(tag);
    name.push(PART);
    let mut p = dest.join(name);
    p.extend(parts);
    p
}

/// Deletes what is in the staging folder `dir` and not in `offered` ([`folded`] paths). Blocking.
fn drop_leftovers(dir: &Path, offered: &std::collections::HashSet<String>) {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if is_dir {
            drop_leftovers(&path, offered);
        }
        if offered.contains(&folded(&path.to_string_lossy())) {
            continue;
        }
        // (a folder is offered only when it is empty: one that holds an offered file is not empty and stays)
        if is_dir {
            let _ = std::fs::remove_dir(&path);
        } else if let Err(e) = std::fs::remove_file(&path) {
            log::warn!("nearby: cannot delete {}, left by an earlier transfer: {e}", path.display());
        }
    }
}

/// The top-level item `target` belongs to (itself, for a top-level file).
fn top_of(dest: &Path, target: &Path) -> PathBuf {
    match target.strip_prefix(dest).ok().and_then(|r| r.components().next()) {
        Some(top) => dest.join(top),
        None => target.to_path_buf(),
    }
}

/// A rename that tries again for a moment: on Windows a virus scanner or the indexer may still hold a just-written file.
async fn rename_retrying(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match tokio::fs::rename(from, to).await {
            Err(e) if tries < 10 && e.kind() == std::io::ErrorKind::PermissionDenied => {
                tries += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            r => return r,
        }
    }
}

fn part(target: &Path) -> PathBuf {
    suffixed(target, PART)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

// ------------------------------------------------------------------------------------------------------------------------- speed test

/// How long each direction of a speed test is counted (the receiving side stops the stream then) and the most a side sends.
const SPEED_TIME: Duration = Duration::from_secs(2);
const SPEED_MAX: u64 = 512 << 20;
/// The start of each direction is not counted: QUIC's congestion control and Wi-Fi's rate are still ramping up. 200 ms was too short:
/// the direction measured first came out 15-25% lower than the same direction measured second (Windows and Mac, 2026-11-18).
const SPEED_WARMUP: Duration = Duration::from_millis(750);
/// The same device may test this one once in this long, and only this many tests run here at once.
pub(crate) const SPEED_SPACING: Duration = Duration::from_secs(10);
pub(crate) const SPEED_AT_ONCE: usize = 2;

fn rate(bytes: u64, micros: u64) -> u64 {
    if micros == 0 { 0 } else { (u128::from(bytes) * 1_000_000 / u128::from(micros)) as u64 }
}

fn rtt_ms(conn: &quinn::Connection) -> u32 {
    conn.rtt().as_millis().min(u128::from(u32::MAX)) as u32
}

/// Runs a speed test with a device: up (this side sends, the other counts and reports), then down (the other side sends, this
/// one counts).
pub async fn speed_test(inner: Arc<Inner>, addrs: Vec<SocketAddr>, peer_id: String) -> SpeedResult {
    if !inner.begin_measuring(&peer_id) {
        return SpeedResult { error: Some("a speed test with the device is running".into()), ..Default::default() };
    }
    let r = speed_client(&inner, &addrs, &peer_id).await;
    inner.end_measuring(&peer_id);
    match r {
        Ok((up, down, rtt, id)) => {
            inner.note_speed(&id, up.min(down), EstimateSource::Measured, rtt);
            SpeedResult { ok: true, up_bps: up, down_bps: down, rtt_ms: rtt, error: None }
        }
        Err(e) => {
            log::info!("nearby: speed test with {peer_id}: {e:#}");
            SpeedResult { ok: false, error: Some(format!("{e:#}")), ..Default::default() }
        }
    }
}

async fn speed_client(inner: &Arc<Inner>, addrs: &[SocketAddr], peer_id: &str) -> anyhow::Result<(u64, u64, u32, String)> {
    let conn = connect(inner, addrs, peer_id).await?;
    let fp = crate::tls::peer_fingerprint(&conn).ok_or_else(|| anyhow!("the device showed no certificate"))?;
    let id = crate::identity::id_of(&fp);
    anyhow::ensure!(peer_id.is_empty() || id == peer_id, "another device answered at that address");
    let (mut send, mut recv) = conn.open_bi().await?;
    let hello = Hello { proto: proto::PROTOCOL, id: inner.me.id.clone(), name: inner.cfg.name.clone(), os: inner.cfg.os.clone(), purpose: Purpose::Speed };
    proto::write_frame(&mut send, &hello).await?;
    let answer: Answer = tokio::time::timeout(CONNECT, proto::read_frame(&mut recv)).await.map_err(|_| anyhow!("no answer from the device"))??;
    if !answer.accept {
        bail!("{}", answer.reason.unwrap_or_else(|| "the device declined".into()));
    }
    // the round trip before the load: after it, the queues the test filled make it look several times longer
    let rtt = rtt_ms(&conn);
    blast(conn.open_uni().await?).await;
    let report: SpeedReport = tokio::time::timeout(SPEED_TIME * 3, proto::read_frame(&mut recv)).await.map_err(|_| anyhow!("the device did not report"))??;
    let stream = tokio::time::timeout(SPEED_TIME * 2, conn.accept_uni()).await.map_err(|_| anyhow!("the device sent nothing"))??;
    let (bytes, micros) = measure(stream).await?;
    let _ = send.finish();
    conn.close(0u32.into(), b"done");
    Ok((rate(report.bytes, report.micros), rate(bytes, micros), rtt, id))
}

/// The other side of a speed test: nothing is written to disk and nothing is asked; it is taken from the devices this one's
/// visibility admits, a few at a time.
async fn speed_serve(inner: &Arc<Inner>, conn: &quinn::Connection, send: &mut quinn::SendStream, recv: &mut quinn::RecvStream, peer_id: &str, fp: &str) -> anyhow::Result<()> {
    let _ = recv;
    let reason = if inner.visibility() == Visibility::Trusted && !inner.trusts(fp) {
        Some("the device only takes files from its trusted devices")
    } else if !inner.begin_speed_test(peer_id) {
        Some("the device is busy with another speed test")
    } else {
        None
    };
    if let Some(reason) = reason {
        proto::write_frame(send, &Answer { accept: false, reason: Some(reason.to_string()), resume: Vec::new() }).await?;
        // (the answer must arrive before the connection goes: the other side closes it once it has read it)
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        return Ok(());
    }
    let r = async {
        proto::write_frame(send, &Answer { accept: true, reason: None, resume: Vec::new() }).await?;
        inner.note_rtt(peer_id, rtt_ms(conn));
        let stream = tokio::time::timeout(SPEED_TIME * 2, conn.accept_uni()).await.map_err(|_| anyhow!("nothing came"))??;
        let (bytes, micros) = measure(stream).await?;
        proto::write_frame(send, &SpeedReport { bytes, micros }).await?;
        blast(conn.open_uni().await?).await;
        let _ = tokio::time::timeout(SPEED_TIME * 3, conn.closed()).await;
        anyhow::Ok(())
    }
    .await;
    inner.end_speed_test(peer_id);
    r
}

/// Sends bytes that do not compress until the other side stops reading, or for a little longer than it counts, or `SPEED_MAX`.
async fn blast(mut s: quinn::SendStream) {
    let mut buf = vec![0u8; 64 << 10];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in buf.chunks_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        b.copy_from_slice(&x.to_le_bytes()[..b.len()]);
    }
    let start = std::time::Instant::now();
    let mut sent = 0u64;
    while sent < SPEED_MAX && start.elapsed() < SPEED_WARMUP + SPEED_TIME + Duration::from_millis(500) {
        // (an error: the other side stopped reading, its time is up)
        if s.write_all(&buf).await.is_err() {
            return;
        }
        sent += buf.len() as u64;
    }
    let _ = s.finish();
}

/// Counts what arrives on a stream for `SPEED_TIME` from its first byte (then stops it), leaving out the warm-up: (bytes, µs).
async fn measure(mut s: quinn::RecvStream) -> anyhow::Result<(u64, u64)> {
    let begun = std::time::Instant::now();
    let mut first: Option<std::time::Instant> = None;
    let mut warm: Option<(std::time::Instant, u64)> = None;
    let mut total = 0u64;
    loop {
        let until = match first {
            Some(f) => f + SPEED_WARMUP + SPEED_TIME,
            None => begun + SPEED_TIME * 2,
        };
        match tokio::time::timeout(until.saturating_duration_since(std::time::Instant::now()), s.read_chunk(1 << 20, false)).await {
            Ok(Ok(Some(c))) => {
                let now = std::time::Instant::now();
                let f = *first.get_or_insert(now);
                total += c.bytes.len() as u64;
                if warm.is_none() && now.duration_since(f) >= SPEED_WARMUP {
                    warm = Some((now, total));
                }
            }
            Ok(Ok(None)) => break,
            Ok(Err(e)) => return Err(e.into()),
            Err(_) => {
                let _ = s.stop(0u32.into());
                break;
            }
        }
    }
    let end = std::time::Instant::now();
    let Some(f) = first else { bail!("nothing arrived") };
    Ok(match warm {
        Some((t, b)) if total > b && end > t => (total - b, end.duration_since(t).as_micros() as u64),
        _ => (total, end.duration_since(f).as_micros().max(1) as u64),
    })
}

// ------------------------------------------------------------------------------------------------------------------------- pairing

/// Starts pairing with a device: both sides show the same code and both users confirm it.
pub async fn pair_with(inner: Arc<Inner>, addrs: Vec<SocketAddr>, peer_id: String, peer_name: String) {
    let r = async {
        let conn = connect(&inner, &addrs, &peer_id).await?;
        let fp = crate::tls::peer_fingerprint(&conn).ok_or_else(|| anyhow!("no certificate"))?;
        anyhow::ensure!(crate::identity::id_of(&fp) == peer_id, "another device answered at that address");
        let (mut send, mut recv) = conn.open_bi().await?;
        let hello = Hello { proto: proto::PROTOCOL, id: inner.me.id.clone(), name: inner.cfg.name.clone(), os: inner.cfg.os.clone(), purpose: Purpose::Pair };
        proto::write_frame(&mut send, &hello).await?;
        pair(&inner, &conn, &mut send, &mut recv, &peer_id, &peer_name, &fp, true).await
    }
    .await;
    if let Err(e) = r {
        log::warn!("nearby: pairing with {peer_id}: {e:#}");
        inner.listener.paired(peer_id, false);
    }
}

/// Both sides of a pairing run this: show the code, wait for this side's user, tell the other side, hear its answer; both yes: trusted.
/// `outgoing`: this side opened the connection. When both devices started pairing at once, the one both pick goes on and the other
/// steps back without a word to the user ([`crate::crossing_winner`]).
#[allow(clippy::too_many_arguments)]
async fn pair(
    inner: &Arc<Inner>,
    conn: &quinn::Connection,
    send: &mut quinn::SendStream,
    recv: &mut quinn::RecvStream,
    peer_id: &str,
    peer_name: &str,
    fp: &str,
    outgoing: bool,
) -> anyhow::Result<()> {
    if inner.visibility() == Visibility::Off {
        conn.close(2u32.into(), b"not visible");
        bail!("not visible");
    }
    let code = crate::tls::pairing_code(conn).ok_or_else(|| anyhow!("no pairing code"))?;
    let Some((ticket, rx)) = inner.ask_pairing(peer_id, outgoing) else {
        log::info!("nearby: pairing with {peer_id} is not asked: it started both ways at once, or too many are waiting");
        conn.close(3u32.into(), b"pairing crossed");
        return Ok(());
    };
    inner.listener.pairing_code(peer_id.to_string(), code);
    let mine = match tokio::time::timeout(DECISION, rx).await {
        Ok(Ok(yes)) => yes,
        // another pairing with the device took this one's place: it asks the user now
        Ok(Err(_)) => {
            log::info!("nearby: pairing with {peer_id} gave way to another one");
            conn.close(3u32.into(), b"pairing crossed");
            return Ok(());
        }
        Err(_) => {
            inner.end_pairing(peer_id, ticket);
            false
        }
    };
    proto::write_frame(send, &PairConfirm { ok: mine }).await?;
    let theirs: PairConfirm = tokio::time::timeout(DECISION, proto::read_frame(recv)).await.map_err(|_| anyhow!("no answer"))??;
    let _ = send.finish();
    // (a device that could not be written down is not trusted, and is not called paired)
    let ok = mine && theirs.ok && inner.trust_device(peer_id, peer_name, fp);
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
    inner.listener.paired(peer_id.to_string(), ok);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_folders_of_one_name_stay_two() {
        let dir = tempfile::tempdir().unwrap();
        for (folder, file) in [("a/docs", "1.txt"), ("b/docs", "2.txt"), ("c/Docs", "3.txt")] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
            std::fs::write(dir.path().join(folder).join(file), b"x").unwrap();
        }
        let (items, sources) = collect(&["a/docs", "b/docs", "c/Docs"].map(|p| dir.path().join(p))).unwrap();
        assert_eq!(items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["docs/1.txt", "docs (2)/2.txt", "Docs (3)/3.txt"]);
        assert_eq!(sources[1], Some(dir.path().join("b/docs/2.txt")));
    }

    #[test]
    fn a_second_stream_for_one_file_is_refused_before_it_writes() {
        let claimed = std::sync::Mutex::new(std::collections::HashSet::new());
        assert!(claim(&claimed, 3), "the first stream for a file goes on");
        assert!(!claim(&claimed, 3), "a second stream for the same file is refused");
        assert!(claim(&claimed, 4), "another file is not refused");
    }

    #[test]
    fn names_written_the_mac_way_go_out_composed_once() {
        // (macOS hands out NFD: e + combining acute; the offer carries the composed letter, at every level)
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("cafe\u{301}");
        std::fs::create_dir_all(folder.join("de\u{301}ja\u{300}")).unwrap();
        std::fs::write(folder.join("de\u{301}ja\u{300}").join("re\u{301}sume\u{301}.txt"), b"x").unwrap();
        let (items, _) = collect(&[folder]).unwrap();
        assert_eq!(items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["caf\u{e9}/d\u{e9}j\u{e0}/r\u{e9}sum\u{e9}.txt"]);
    }

    #[test]
    fn two_folders_stay_separate_when_their_first_name_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        let mut items = ["docs/a", "docs (2)/b", "docs/sub/c", "docs (2)/sub/d"]
            .map(|path| Item { path: path.into(), ..Default::default() });
        for _ in 0..2 {
            let paths = targets(dir.path(), &items);
            let tops = paths.iter().map(|p| top_of(dir.path(), p)).collect::<Vec<_>>();
            assert_ne!(tops[0], dir.path().join("docs"));
            assert_ne!(tops[1], dir.path().join("docs"));
            assert_ne!(tops[0], tops[1]);
            assert_eq!(tops[0], tops[2]);
            assert_eq!(tops[1], tops[3]);
            items.reverse();
        }
    }

    #[test]
    fn taken_names_get_a_number_and_folders_keep_their_inside() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("pics")).unwrap();
        let items = vec![
            Item { path: "a.txt".into(), size: 1, ..Default::default() },
            Item { path: "pics/1.jpg".into(), size: 1, ..Default::default() },
            Item { path: "pics/sub/2.jpg".into(), size: 1, ..Default::default() },
            Item { path: "new.bin".into(), size: 1, ..Default::default() },
        ];
        let t = targets(dir.path(), &items);
        assert_eq!(t[0], dir.path().join("a (2).txt"));
        assert_eq!(t[1], dir.path().join("pics (2)").join("1.jpg"));
        assert_eq!(t[2], dir.path().join("pics (2)").join("sub").join("2.jpg"));
        assert_eq!(t[3], dir.path().join("new.bin"));
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_in_a_folder_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), b"x").unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(folder.join("s")).unwrap();
        let (items, sources) = collect(&[folder.clone()]).unwrap();
        assert_eq!(items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["project/a.txt"]);
        assert_eq!(sources, [Some(folder.join("a.txt"))]);
        assert!(collect(&[folder.join("s")]).is_err(), "nothing to send");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_an_icon_of_its_own_on_the_mac_can_be_sent() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("project");
        std::fs::create_dir_all(folder.join("only an icon")).unwrap();
        std::fs::write(folder.join("a.txt"), b"x").unwrap();
        for with_icon in [&folder, &folder.join("only an icon")] {
            std::fs::write(with_icon.join("Icon\r"), b"").unwrap();
        }
        let (items, sources) = collect(&[folder.clone()]).unwrap();
        assert!(items.iter().all(|i| proto::safe_parts(&i.path).is_some()), "the other side refuses an offer with such a name: {items:?}");
        assert_eq!(items.iter().map(|i| (i.path.as_str(), i.dir)).collect::<Vec<_>>(), [("project/a.txt", false), ("project/only an icon", true)]);
        assert_eq!(sources, [Some(folder.join("a.txt")), None]);
    }

    #[test]
    fn paths_that_differ_only_in_case_do_not_land_on_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let items = vec![
            Item { path: "Docs/Report.txt".into(), size: 1, ..Default::default() },
            Item { path: "Docs/report.txt".into(), size: 1, ..Default::default() },
            Item { path: "docs/other.txt".into(), size: 1, ..Default::default() },
        ];
        let t = targets(dir.path(), &items);
        assert_eq!(t[0], dir.path().join("Docs").join("Report.txt"));
        assert_eq!(t[1], dir.path().join("Docs").join("report (2).txt"));
        // (one top-level folder for both spellings of it)
        assert_eq!(t[2], dir.path().join("Docs").join("other.txt"));
        let top = vec![Item { path: "A.txt".into(), ..Default::default() }, Item { path: "a.txt".into(), ..Default::default() }];
        let t = targets(dir.path(), &top);
        assert_eq!(t, vec![dir.path().join("A.txt"), dir.path().join("A (2).txt")]);
    }

    #[test]
    fn two_senders_of_one_name_never_share_their_unfinished_files() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let to = vec![d.join("Photos").join("a.jpg"), d.join("Photos").join("b.jpg")];
        let first = OwnStages::take(d, &to, "phone");
        let other = OwnStages::take(d, &to, "laptop");
        let again = OwnStages::take(d, &to, "phone");
        let at = |own: &OwnStages| staging(d, &to[0], &own.tag);
        let places: std::collections::HashSet<PathBuf> = [&first, &other, &again].map(at).into();
        assert_eq!(places.len(), 3);
        // the first one broke: the next try of the same device finds its parts
        let place = at(&first);
        drop(first);
        assert_eq!(at(&OwnStages::take(d, &to, "phone")), place);
    }

    #[test]
    fn a_very_long_name_has_room_for_what_is_put_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let names = ["a".repeat(255), "a".repeat(254) + "b", "文".repeat(83) + ".txt"];
        let mut stages = std::collections::HashSet::new();
        for name in &names {
            let stage = staging(dir.path(), &dir.path().join(name), ".12345678");
            assert!(stage.to_string_lossy().ends_with(PART));
            std::fs::write(&stage, b"x").unwrap();
            assert!(stages.insert(stage), "{name}");
            std::fs::write(dir.path().join(name), b"x").unwrap();
            // the name is taken now: the next one with it gets a number
            std::fs::write(dir.path().join(free_name(dir.path(), name)), b"y").unwrap();
        }
    }

    #[test]
    fn links_must_stay_inside_what_was_sent() {
        assert!(link_stays_inside("App.app/Contents/Frameworks/Lib", "Versions/Current/Lib"));
        assert!(link_stays_inside("App.app/Contents/x", "../Resources/y"));
        assert!(!link_stays_inside("App.app/x", "../../etc/passwd"));
        assert!(!link_stays_inside("App.app/x", "../Other.app"));
        assert!(!link_stays_inside("lonely-link", "target"));
        assert!(!link_stays_inside("App.app/x", "/etc/passwd"));
        assert!(!link_stays_inside("App.app/x", "C:/Windows"));
        // a private security report: through another link of the same transfer, then up
        let accented: std::collections::HashSet<String> = [folded("App/d/caf\u{e9}")].into();
        assert!(!link_stays_inside_of("App/d/x", "cafe\u{301}/../..", &accented), "the same name written the other way");
        assert!(kept_its_name(Path::new("in/App (2)/d/SUB"), "App/d/SUB") && !kept_its_name(Path::new("in/App/d/SUB (2)"), "App/d/SUB"));
        let links: std::collections::HashSet<String> = [folded("App.app/a/l")].into();
        assert!(!link_stays_inside_of("App.app/x", "a/l/../../y", &links), "through the link a/l");
        assert!(!link_stays_inside_of("App.app/x", "a/L/../../y", &links), "case-variant through the link a/l");
        assert!(link_stays_inside_of("App.app/x", "a/l", &links), "a link to the link itself is fine");
        assert!(link_stays_inside_of("App.app/x", "a/m/../y", &links), "another folder on the way is fine");
        // the link's own folder runs through another link: it would be made wherever that one points
        let chain: std::collections::HashSet<String> = ["Top/x/l1", "Top/x/l1/l2"].into_iter().map(folded).collect();
        assert!(link_stays_inside_of("Top/x/l1", "..", &chain), "the first link itself stays inside");
        assert!(!link_stays_inside_of("Top/x/l1/l2", "../..", &chain), "made through l1");
        assert!(!link_stays_inside_of("Top/X/L1/l2/l3", "a", &chain), "case-variant, deeper");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_nowhere_keeps_its_name() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("/nowhere/at/all", dir.path().join("a.txt")).unwrap();
        assert_eq!(free_name(dir.path(), "a.txt"), "a (2).txt");
    }

    #[cfg(unix)]
    #[test]
    fn invalid_utf8_file_does_not_open_or_match_replacement_sibling() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        let dir = tempfile::tempdir().unwrap();
        let invalid = dir.path().join(OsString::from_vec(b"bad-\xff.txt".to_vec()));
        let replacement = dir.path().join("bad-\u{FFFD}.txt");
        std::fs::write(&invalid, b"invalid-utf8").unwrap();
        std::fs::write(&replacement, b"replacement-sibling").unwrap();

        let err = collect(&[invalid]).unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "expected UTF-8 error, got: {err}");

        let folder = dir.path().join("bundle");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(OsString::from_vec(b"nested-\xff.txt".to_vec())), b"invalid-nested").unwrap();
        std::fs::write(folder.join("nested-\u{FFFD}.txt"), b"replacement-nested").unwrap();
        let nested_err = collect(&[folder]).unwrap_err();
        assert!(nested_err.to_string().contains("UTF-8"), "expected UTF-8 error for nested entry, got: {nested_err}");

        let raw_dir = dir.path().join(OsString::from_vec(b"dir-\xff".to_vec()));
        let rep_dir = dir.path().join("dir-\u{FFFD}");
        std::fs::create_dir(&raw_dir).unwrap();
        std::fs::create_dir(&rep_dir).unwrap();
        std::fs::write(raw_dir.join("note.txt"), b"from-raw-dir").unwrap();
        std::fs::write(rep_dir.join("note.txt"), b"from-rep-dir").unwrap();
        let (items, sources) = collect(&[raw_dir.join("note.txt")]).unwrap();
        assert_eq!(items.iter().map(|i| i.path.as_str()).collect::<Vec<_>>(), ["note.txt"]);
        assert_eq!(sources, [Some(raw_dir.join("note.txt"))]);
        assert_ne!(sources[0].as_ref(), Some(&rep_dir.join("note.txt")));
    }

    #[cfg(windows)]
    #[test]
    fn non_utf8_wire_name_is_rejected() {
        use std::os::windows::ffi::OsStringExt as _;

        let bad = std::ffi::OsString::from_wide(&[b'b' as u16, 0xD800, b'.' as u16]);
        let err = wire_name(&bad, Path::new("bad")).unwrap_err();
        assert!(err.to_string().contains("UTF-8"), "expected UTF-8 error, got: {err}");
    }
}
