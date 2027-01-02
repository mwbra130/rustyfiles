//! A small parallel map over `0..n` with scoped threads. The results come back in order, so the output does not depend
//! on how many threads there were.

use std::sync::atomic::{AtomicUsize, Ordering};

pub fn par_map<T: Send>(n: usize, threads: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let threads = threads.min(n);
    if threads <= 1 {
        return (0..n).map(f).collect();
    }
    let next = AtomicUsize::new(0);
    // the calling thread takes a share too, so one fewer thread is started for the same work: at the size
    // where pictures just turn parallel, the stages are short and a started thread is a real part of them
    let run = || {
        let mut mine = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                break;
            }
            mine.push((i, f(i)));
        }
        mine
    };
    let parts: Vec<Vec<(usize, T)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads - 1).map(|_| s.spawn(&run)).collect();
        let mine = run();
        let mut parts: Vec<_> = handles.into_iter().map(|h| h.join().expect("an encoder thread panicked")).collect();
        parts.push(mine);
        parts
    });
    let mut out: Vec<Option<T>> = (0..n).map(|_| None).collect();
    for (i, v) in parts.into_iter().flatten() {
        out[i] = Some(v);
    }
    out.into_iter().map(|v| v.unwrap()).collect()
}

/// How many threads to use for a picture: what was asked for, or (0) all of them for big pictures and one for small.
pub fn thread_count(asked: usize, pixels: usize) -> usize {
    if asked > 0 {
        asked
    } else if pixels < 400_000 {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get())
    }
}

/// Runs `f` over disjoint chunks (slices of one buffer, say) on scoped threads, results in chunk order, so each
/// chunk can be written where it belongs instead of being built apart and copied in.
pub fn par_chunks<T: Send, R: Send>(chunks: Vec<T>, threads: usize, f: impl Fn(usize, T) -> R + Sync) -> Vec<R> {
    let n = chunks.len();
    let threads = threads.min(n);
    if threads <= 1 {
        return chunks.into_iter().enumerate().map(|(i, c)| f(i, c)).collect();
    }
    let next = AtomicUsize::new(0);
    let pool = std::sync::Mutex::new(chunks.into_iter().map(Some).collect::<Vec<_>>());
    let parts: Vec<Vec<(usize, R)>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                s.spawn(|| {
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        let chunk = pool.lock().unwrap_or_else(|e| e.into_inner())[i].take().expect("a chunk taken twice");
                        mine.push((i, f(i, chunk)));
                    }
                    mine
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("an encoder thread panicked")).collect()
    });
    let mut out: Vec<Option<R>> = (0..n).map(|_| None).collect();
    for (i, v) in parts.into_iter().flatten() {
        out[i] = Some(v);
    }
    out.into_iter().map(|v| v.unwrap()).collect()
}
