//! The Dock checks the count when Windows shows or moves a banner or reports a change to the notification folder.
//! Both signals share one timer. The open panel reads the list itself, so the worker pauses until it closes.
//! Windows does not guarantee a folder change for every notification. A silent notification can still go unnoticed.
//!
//! Only a COUNT is kept: the notifications read for it are dropped on the spot, with their texts.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use super::{Access, HintNotice, HintTimer};
use crate::sysstatus::{Hub, Subscription, init_mta};
use crate::watch::DirWatch;

/// What the dot knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotCount {
    pub access: Access,
    pub count: usize,
}

static BANNERS: LazyLock<Hub<Instant>> = LazyLock::new(Hub::new);

pub(crate) fn banner_shown() {
    BANNERS.publish(Instant::now());
}

enum Msg {
    Banner(Instant),
    /// The folder changed at this instant.
    Hint(Instant),
    /// The panel reported a reading: take it as the count (no read).
    Set(DotCount),
    /// The panel opened (true) or went away (false).
    Pause(bool),
    Quit,
}

/// The folder Windows keeps the notification database in.
pub fn notifications_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join(r"Microsoft\Windows\Notifications"))
}

/// Modified time and byte length of Windows' notification database files. Cheap (`stat` only, never opens the files), used before
/// and after a read to detect when `GetNotificationsAsync` itself made Windows write to the watched folder (issue 824).
pub(super) fn db_stamp(dir: &Path) -> [(Option<SystemTime>, u64); 3] {
    let one = |name: &str| {
        std::fs::metadata(dir.join(name))
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
            .unwrap_or((None, 0))
    };
    [one("wpndatabase.db"), one("wpndatabase.db-wal"), one("wpndatabase.db-shm")]
}

pub(super) fn log_notice(where_from: &str, notice: HintNotice) {
    match notice {
        HintNotice::None => {}
        HintNotice::SelfWriteEchoIgnored => {
            log::info!("notifications ({where_from}): reading the list modified the notification database; ignoring self-triggered folder echoes (issue 824)");
        }
        HintNotice::SlowedDown => {
            log::info!("notifications ({where_from}): the folder keeps changing but the count does not; slowing hint reads down (issue 824)");
        }
        HintNotice::Stopped => {
            log::warn!("notifications ({where_from}): the folder keeps changing after self-writing reads; stopping hint reads until the panel opens (issue 824)");
        }
    }
}

/// The dot's worker. Dropping it ends the thread and the folder watch.
pub struct Dot {
    tx: Sender<Msg>,
    hinted: bool,
    _banners: Subscription,
    _watch: Option<DirWatch>,
    _end: Subscription,
}

impl Dot {
    /// Whether the folder is being watched.
    pub fn hinted(&self) -> bool {
        self.hinted
    }

    /// The panel opened (hint reads stop: it reads the list itself) or went away (reads only if the panel closed before reporting).
    pub fn pause(&self, paused: bool) {
        let _ = self.tx.send(Msg::Pause(paused));
    }

    /// The panel reported what it saw.
    pub fn set(&self, c: DotCount) {
        let _ = self.tx.send(Msg::Set(c));
    }
}

/// Starts the worker: one read now, then one per burst of banners or folder changes. `callback` runs on the worker's thread, only when the count
/// differs from the one told before.
pub fn start(callback: impl Fn(DotCount) + Send + 'static) -> Dot {
    let (tx, rx) = channel::<Msg>();
    let banner_tx = tx.clone();
    let started = Instant::now();
    let banners = BANNERS.subscribe(move |&at| {
        // The first read already covers any banner the hub remembers from before this worker started.
        if at >= started {
            let _ = banner_tx.send(Msg::Banner(at));
        }
    });
    let hint_tx = tx.clone();
    let dir = notifications_dir().filter(|d| d.is_dir());
    // (the debounce here is the folder watcher's own; the worker settles again on top of it)
    let watch = dir.as_ref().and_then(|dir| {
        crate::watch::watch_dir(dir, Duration::from_millis(300), move || {
            let _ = hint_tx.send(Msg::Hint(Instant::now()));
        })
        .map_err(|e| log::debug!("notifications: the folder cannot be watched ({e}); banners and the panel can still update the count"))
        .ok()
    });
    let hinted = watch.is_some();
    let spawned = std::thread::Builder::new().name("rf-toast-dot".into()).spawn(move || {
        init_mta();
        let mut last: Option<DotCount> = None;
        let mut last_read: Option<Instant> = None;
        // (the timer only decides WHEN; every wait below is the time it asks for, so a second hint inside the wait cannot shorten it)
        let mut timer = HintTimer::default();
        let tell = |c: DotCount, last: &mut Option<DotCount>| {
            if *last != Some(c) {
                callback(c);
                *last = Some(c);
            }
        };
        let read = |last_read: &mut Option<Instant>| -> (Option<DotCount>, Instant, bool) {
            let before = dir.as_deref().map(db_stamp);
            let got = super::listener::count_now().map(|(access, count)| DotCount { access, count });
            let after = dir.as_deref().map(db_stamp);
            let finished = Instant::now();
            *last_read = Some(finished);
            let may_read = got.is_some_and(|c| c.access.may_read());
            let wrote_self = may_read && matches!((before, after), (Some(a), Some(b)) if a != b);
            (got, finished, wrote_self)
        };
        let (initial, finished, wrote_self) = read(&mut last_read);
        if let Some(c) = initial {
            tell(c, &mut last);
        }
        log_notice("dot", timer.read_done(initial.is_some(), finished, wrote_self));
        loop {
            let (due, late) = (timer.due(last_read), timer.late_look());
            let look_only = late.is_some_and(|l| due.is_none_or(|d| l < d));
            let msg = match if look_only { late } else { due } {
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            match msg {
                Some(Msg::Quit) => break,
                Some(Msg::Set(c)) => {
                    tell(c, &mut last);
                    let now = Instant::now();
                    last_read = Some(now);
                    timer.panel_told(now, c.access.may_read() && c.count > 0);
                }
                Some(Msg::Banner(at)) => timer.banner(at),
                Some(Msg::Hint(at)) => timer.hint(at),
                Some(Msg::Pause(p)) => timer.set_paused(p, Instant::now()),
                None if look_only => {
                    timer.late_look_done();
                    // (Windows' own store, opened for reading only: it makes no change in the folder, so no echo)
                    if let Some(now) = last.filter(|c| c.access.may_read())
                        && let Some(count) = super::store::count()
                    {
                        tell(DotCount { count, ..now }, &mut last);
                    }
                }
                None => {
                    let before = last;
                    let (got, finished, wrote_self) = read(&mut last_read);
                    if let Some(c) = got {
                        tell(c, &mut last);
                    }
                    log_notice("dot", timer.read_done(last != before, finished, wrote_self));
                }
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("notifications: the dot's thread did not start: {e}");
    }
    let quit = tx.clone();
    Dot {
        tx,
        hinted,
        _banners: banners,
        _watch: watch,
        _end: Subscription::new(move || {
            let _ = quit.send(Msg::Quit);
        }),
    }
}
