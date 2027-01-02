//! The notifications other programs have posted (the toasts in Windows' notification list), read for the dock's bell panel.
//!
//! WHAT WORKS WITHOUT A PACKAGE (checked on this machine, build 26300, from a program with no package identity): the WinRT
//! `UserNotificationListener` answers `GetAccessStatus()` and `GetNotificationsAsync(Toast)` (8 to 10 ms a call on that machine, seconds
//! on others: so the list is read by [`store`] and that call is only the way back), each item gives its
//! program (`AppInfo`: display name and AppUserModelID), its time and the text of its `ToastGeneric` binding. What does NOT work is
//! the push event `NotificationChanged`: it throws `0x80070490` without package identity.
//! While the panel is closed, [`hint`] checks the count after a banner appears or the notification folder changes.
//!
//! NO CONSENT PROMPT. The access is read with `GetAccessStatus()`, which only reports the user's choice and never asks. The call that
//! asks (`RequestAccessAsync`, which shows a consent prompt and needs a window) is never made by this code, and the list is only read
//! when the status says `Allowed`; otherwise the panel says so in one line and offers a button to Windows' own privacy page
//! (`ms-settings:privacy-notifications`). A test below reads this module's source and fails if that call ever appears in code.
//!
//! PRIVACY. The texts of notifications are the user's. They are never logged and never written to a file ([`Toast`]'s `Debug` prints
//! only an id and lengths); they live in memory while the panel is open and are dropped when it closes. What stays after closing is
//! a count (the dot).
//!
//! REMOVING. `RemoveNotification(id)` and `ClearNotifications()` are documented calls of the same class; whether they take effect for
//! a program without package identity was not known when this was written (the probe of the research did not call them: they
//! change the user's list), so they were first shipped OFF. Trying the panel showed that the clearing was missed: they are
//! ON now ([`removal_enabled`]; `RUSTYFILES_TOASTS_REMOVE=0` turns them off). The panel offers the small x and "clear all" only
//! while [`RemoveWatch`] has not caught them doing nothing, and a call that returns an error hides them at once: if Windows does
//! not obey a program without package identity, the x simply goes away after the first try. In the made-up mode (below) they work
//! on the made-up list.
//!
//! THE PURE PARTS, tested: the access decision, grouping and ordering, the three-line clamp, the relative time, the difference between
//! two polls (so the list does not flicker or lose the keyboard cursor), the remove watch, what a poll that failed does (nothing)
//! and the timing of the hint reads ([`HintTimer`]). The Windows
//! calls are [`listener`] and [`hint`]; the clock conversions at the end of this file.

pub mod activate;
pub mod hint;
pub mod listener;
pub mod mute;
mod restext;
mod store;

use std::fmt;
use std::time::{Duration, Instant};

/// How often the open panel reads the list again. Windows has no event for a program without package identity.
pub const POLL_EVERY: Duration = Duration::from_secs(2);
/// How long the listener waits after a `Remove` before reading the list back, so rapid clicks batch into one read.
pub const REMOVE_SETTLE: Duration = Duration::from_millis(250);
/// Longest a burst of rapid removals may delay the follow-up read from the first click in the burst.
pub const REMOVE_MAX_WAIT: Duration = Duration::from_millis(750);
/// Windows HRESULT when a notification is already gone (`ERROR_NOT_FOUND`).
pub const HR_NOT_FOUND: i32 = 0x80070490u32 as i32;

/// Whether a batch of `RemoveNotification` calls should hide removal buttons globally.
/// An already-gone notification (`ERROR_NOT_FOUND`) is not treated as a refusal.
pub fn batch_refused(total: usize, succeeded: usize, non_not_found_failed: usize) -> bool {
    total > 0 && succeeded == 0 && non_not_found_failed > 0
}

/// When the listener should run its debounced follow-up read after one or more queued `Remove` calls:
/// `REMOVE_SETTLE` after the last click, capped at `REMOVE_MAX_WAIT` after the first click in the burst.
pub fn remove_burst_due(burst: Option<(Instant, Instant)>) -> Option<Instant> {
    burst.map(|(first, last)| (last + REMOVE_SETTLE).min(first + REMOVE_MAX_WAIT))
}

/// The page of Windows' settings where the user allows notification access.
pub const PRIVACY_PAGE: &str = "ms-settings:privacy-notifications";

/// The longest title and body kept (characters). A toast's text can be anything a program sends; the panel shows three lines.
pub const MAX_TITLE: usize = 160;
pub const MAX_BODY: usize = 600;
/// Minimum toast count before `read()` fans out WinRT property queries across MTA worker threads (issue 5190).
pub const READ_PARALLEL_MIN: usize = 16;
/// Maximum MTA worker threads used to read toast metadata concurrently (issue 5190).
pub const READ_MAX_WORKERS: usize = 8;

/// How many MTA threads to use when reading `items` notifications (pure).
pub fn read_worker_count(items: usize) -> usize {
    if items < READ_PARALLEL_MIN { 1 } else { (items / 8).clamp(1, READ_MAX_WORKERS) }
}

/// Extracts `(title, body)` from a toast's text elements, skipping blank/whitespace-only entries (issue 5189).
/// Returns `None` when nothing readable remains so zero-content toasts are omitted from both panel and badge.
pub fn toast_texts(elements: impl IntoIterator<Item = String>) -> Option<(String, String)> {
    let mut kept = elements.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let title: String = kept.next()?.chars().take(MAX_TITLE).collect();
    let body: String = kept.collect::<Vec<_>>().join("\n").chars().take(MAX_BODY).collect();
    Some((title, body))
}

/// One notification as the panel draws it.
#[derive(Clone, PartialEq, Eq)]
pub struct Toast {
    /// Windows' number of this notification (stable while it is in the list): what is removed by, and what the panel tells two
    /// polls' items apart by.
    pub id: u32,
    /// The program's AppUserModelID (what starts it), empty when Windows would not say.
    pub app_id: String,
    /// The program's name for people.
    pub app: String,
    pub title: String,
    pub body: String,
    /// When it arrived: seconds since 1970-01-01, UTC. 0 when Windows did not say (the panel then shows no age: see [`age_of`]).
    pub created: i64,
}

impl fmt::Debug for Toast {
    /// Never the texts: a stray `{:?}` in a log must not carry the user's notifications.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Toast #{} (title {} chars, body {} chars)", self.id, self.title.chars().count(), self.body.chars().count())
    }
}

// ------------------------------------------------------------------ access

/// What Windows reports about the user's choice for notification access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawAccess {
    Allowed,
    Denied,
    /// The user has not been asked.
    Unspecified,
    /// The call itself failed (no such service on this machine).
    Failed,
}

/// What the panel does about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// The list may be read.
    Granted,
    /// The user said no.
    Denied,
    /// The user has not been asked and this code never asks (it would show a consent prompt): the panel points to Windows' page.
    NotAsked,
    /// The listener could not be had.
    Unavailable,
}

/// The decision. Only `Allowed` reads the list; nothing here ever leads to a call that asks.
pub fn access_of(raw: RawAccess) -> Access {
    match raw {
        RawAccess::Allowed => Access::Granted,
        RawAccess::Denied => Access::Denied,
        RawAccess::Unspecified => Access::NotAsked,
        RawAccess::Failed => Access::Unavailable,
    }
}

impl Access {
    pub fn may_read(self) -> bool {
        self == Access::Granted
    }
}

/// Whether the bell wears its dot: access is there and the list is not empty.
pub fn dot_visible(access: Access, count: usize) -> bool {
    access.may_read() && count > 0
}

/// How many of the listed notifications the panel can show. An item Windows will not hand over or will not give a number for is
/// left out of the panel so the bell leaves it out of its count too and the two cannot disagree (issue 4843).
pub fn readable_count(ids: impl Iterator<Item = Option<u32>>) -> usize {
    ids.filter(|id| id.is_some()).count()
}

// ------------------------------------------------------------------ a made-up list, for trying the panel

/// `RUSTYFILES_TOASTS_FAKE` makes the reader answer with a MADE-UP state instead of asking Windows, so the panel can be tried (and its
/// removing, which changes a list) without touching the user's real notifications: `many` (a list of invented notifications that the
/// x and "clear all" really remove, in memory), `arriving` (the same list, but it begins with one notification and another arrives at
/// every poll, so the panel can be watched growing), `empty`, `denied`, `notasked`. Nothing is read from Windows and nothing is
/// changed there in this mode. Off unless the variable is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fake {
    Many,
    Arriving,
    Empty,
    Denied,
    NotAsked,
}

pub fn parse_fake(v: &str) -> Option<Fake> {
    match v.trim().to_ascii_lowercase().as_str() {
        "many" => Some(Fake::Many),
        "arriving" => Some(Fake::Arriving),
        "empty" => Some(Fake::Empty),
        "denied" => Some(Fake::Denied),
        "notasked" => Some(Fake::NotAsked),
        _ => None,
    }
}

pub fn fake_from_env() -> Option<Fake> {
    std::env::var("RUSTYFILES_TOASTS_FAKE").ok().and_then(|v| parse_fake(&v))
}

/// The variable that turns the x and "clear all" OFF in the real mode (`0`, `false`, `no` or `off`); see the header.
pub const REMOVE_ENV: &str = "RUSTYFILES_TOASTS_REMOVE";

/// Whether removing is offered at all: on the made-up list always (it is in memory), on the other made-up states never (there is
/// nothing to remove), and on the real list unless the variable says no.
pub fn removal_enabled(fake: Option<Fake>, env: Option<&str>) -> bool {
    match fake {
        Some(Fake::Many | Fake::Arriving) => true,
        Some(_) => false,
        None => !env.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off")),
    }
}

/// The invented list: three programs without an AppUserModelID (so a click starts nothing), a long title, a body of five lines, and
/// ages of seconds, minutes, hours, a day and several days.
pub fn fake_toasts(now: i64) -> Vec<Toast> {
    let t = |id: u32, app: &str, title: &str, body: &str, age: i64| Toast { id, app_id: String::new(), app: app.into(), title: title.into(), body: body.into(), created: now - age };
    vec![
        t(1001, "Deneme Posta", "Yeni ileti", "Toplantı yarın saat ikide.\nGündem ekte.", 20),
        t(1002, "Deneme Posta", "Başka bir ileti", "", 5 * 60 + 10),
        t(1003, "Deneme Sohbet", "Bir başlık, ekrana sığmayacak kadar uzun bir başlık olsun diye uzatılmış", "Birinci satır\nİkinci satır\nÜçüncü satır\nDördüncü satır\nBeşinci satır", 2 * 3_600 + 30),
        t(1004, "Deneme Sohbet", "Kısa", "Tek satırlık bir metin.", 26 * 3_600),
        t(1005, "Deneme Takvim", "Etkinlik", "Bu bir deneme bildirimidir; gerçek bir bildirim değildir.", 3 * 86_400),
    ]
}

/// What a poll found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub access: Access,
    pub toasts: Vec<Toast>,
    /// A remove call returned an error: the x and "clear all" are not offered any more.
    pub remove_refused: bool,
}

impl Snapshot {
    pub fn empty(access: Access) -> Snapshot {
        Snapshot { access, toasts: Vec::new(), remove_refused: false }
    }

    /// Whether the panel draws the x on its notifications and "clear all": there is a list to remove from and removing is not off.
    /// One answer for the header and for every row, worked out once per drawing from the snapshot being drawn.
    pub fn removal_offered(&self) -> bool {
        self.access.may_read() && !self.toasts.is_empty() && !self.remove_refused
    }
}

// ------------------------------------------------------------------ grouping and order

/// The notifications of one program, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub app_id: String,
    pub app: String,
    /// Indices into the list that was grouped.
    pub items: Vec<usize>,
}

pub fn group_key(t: &Toast) -> String {
    if t.app_id.trim().is_empty() { t.app.trim().to_lowercase() } else { t.app_id.trim().to_lowercase() }
}

fn newest_first(a: &Toast, b: &Toast) -> std::cmp::Ordering {
    b.created.cmp(&a.created).then(b.id.cmp(&a.id))
}

/// Groups by program: inside a group the newest first, and the group of the newest notification first. Equal times are told apart by
/// the id (the later one is newer), so the order never depends on the order Windows listed them in.
pub fn group(toasts: &[Toast]) -> Vec<Group> {
    let mut order: Vec<usize> = (0..toasts.len()).collect();
    order.sort_by(|&a, &b| newest_first(&toasts[a], &toasts[b]));
    let mut groups: Vec<(String, Group)> = Vec::new();
    for i in order {
        let key = group_key(&toasts[i]);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => g.items.push(i),
            None => groups.push((key, Group { app_id: toasts[i].app_id.clone(), app: toasts[i].app.clone(), items: vec![i] })),
        }
    }
    // (the groups were opened in the order of their newest item, which is the order of `order`)
    groups.into_iter().map(|(_, g)| g).collect()
}

/// The ids in the order they are drawn (group after group): what the keyboard walks along.
pub fn draw_order(toasts: &[Toast], groups: &[Group]) -> Vec<u32> {
    groups.iter().flat_map(|g| g.items.iter().map(|&i| toasts[i].id)).collect()
}

// ------------------------------------------------------------------ the three-line clamp

/// A text cut to what the panel shows: at most `max_lines` non-empty lines (the lines of the toast; each is wrapped by the panel,
/// which clamps the wrapped text to the same number of lines again), and at most `max_chars` characters in all. Whatever was cut
/// ends in an ellipsis. Blank lines and the spaces around lines are dropped.
pub fn clamp_text(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    let mut cut = false;
    for (lines, line) in text.split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty()).enumerate() {
        if lines == max_lines {
            cut = true;
            break;
        }
        if lines > 0 {
            out.push('\n');
        }
        let room = max_chars.saturating_sub(out.chars().count());
        let n = line.chars().count();
        if n > room {
            out.extend(line.chars().take(room.saturating_sub(1)));
            cut = true;
            break;
        }
        out.push_str(line);
    }
    if cut {
        // (no ellipsis after an ellipsis, and none on an empty text)
        let trimmed = out.trim_end().trim_end_matches('…').len();
        out.truncate(trimmed);
        if !out.is_empty() {
            out.push('…');
        }
    }
    out
}

/// The body as the panel shows it: three lines.
pub fn body_lines(body: &str) -> String {
    clamp_text(body, 3, 240)
}

// ------------------------------------------------------------------ time

/// How long ago, as the panel says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ago {
    /// Less than a minute (or a clock that is behind the notification's).
    Now,
    Minutes(u32),
    Hours(u32),
    /// A day older than 24 hours whose date is the day before today.
    Yesterday,
    /// Older: the panel writes the date.
    Date,
}

/// `age_secs` is now minus the notification's time; `today` and `then` are the local calendar days (any consistent day count).
pub fn ago(age_secs: i64, today: i64, then: i64) -> Ago {
    if age_secs < 60 {
        Ago::Now
    } else if age_secs < 3_600 {
        Ago::Minutes((age_secs / 60) as u32)
    } else if age_secs < 86_400 {
        Ago::Hours((age_secs / 3_600) as u32)
    } else if today - then == 1 {
        Ago::Yesterday
    } else {
        Ago::Date
    }
}

/// The age of a notification, or `None` when Windows gave it no time (`created` is 0): it is then shown without an age, not as 1970.
/// `then` is only called for a known time (it converts to a local calendar day).
pub fn age_of(created: i64, now: i64, today: i64, then: impl FnOnce() -> i64) -> Option<Ago> {
    (created > 0).then(|| ago(now - created, today, then()))
}

// ------------------------------------------------------------------ a poll that failed

/// One turn of the reader, after Windows was asked: `read` is the list, or `None` when the list could not be had this time (a failed
/// call is NOT an empty list: it must not empty the panel, clear the dot, or teach [`RemoveWatch`] that a removal worked). Returns the
/// snapshot to tell the panel, or `None` when there is nothing new to tell.
pub fn take_turn<'a>(read: Option<Snapshot>, removal: &mut RemoveWatch, refused: bool, removal_on: bool, last: &'a mut Option<Snapshot>) -> Option<&'a Snapshot> {
    let mut snap = read?;
    // (the reader sees every reading, also the ones that are told to nobody because nothing changed)
    removal.polled(&snap.toasts.iter().map(|t| t.id).collect::<Vec<_>>());
    snap.remove_refused = refused || !removal_on || !removal.offer();
    if last.as_ref() == Some(&snap) {
        return None;
    }
    *last = Some(snap);
    last.as_ref()
}

// ------------------------------------------------------------------ between two polls

/// What differs between two polls.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<u32>,
    pub removed: Vec<u32>,
    /// In both, with other contents.
    pub changed: Vec<u32>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }
}

/// Compares two lists by id. An empty difference means the panel has nothing to redraw (it does not flicker on a poll that found the
/// same list), whatever order Windows listed the items in.
pub fn diff(old: &[Toast], new: &[Toast]) -> Diff {
    let mut d = Diff::default();
    for n in new {
        match old.iter().find(|o| o.id == n.id) {
            None => d.added.push(n.id),
            Some(o) if o != n => d.changed.push(n.id),
            Some(_) => {}
        }
    }
    d.removed = old.iter().filter(|o| !new.iter().any(|n| n.id == o.id)).map(|o| o.id).collect();
    d
}

/// Where the keyboard cursor is after the list changed. It stays on its notification; when that one is gone it goes to the one that
/// followed it (else the one before it) in the old order that is still there; with nothing left it is gone. No cursor stays none.
pub fn keep_cursor(old_order: &[u32], cursor: Option<u32>, new_order: &[u32]) -> Option<u32> {
    let c = cursor?;
    if new_order.contains(&c) {
        return Some(c);
    }
    let at = old_order.iter().position(|&i| i == c)?;
    old_order[at + 1..].iter().chain(old_order[..at].iter().rev()).copied().find(|i| new_order.contains(i)).or_else(|| new_order.first().copied())
}

// ------------------------------------------------------------------ does removing work

/// Notices a remove call that does nothing. A program without package identity may be allowed to ask and still not be obeyed; the
/// panel must not keep offering an x that does nothing. After a removal was asked, the notification should be gone from the next
/// polls; one that is still listed after [`RemoveWatch::LOOKS`] polls means the call is ignored. One that went settles it the other way.
#[derive(Clone, Debug, Default)]
pub struct RemoveWatch {
    asked: Vec<(u32, u8)>,
    works: bool,
    ignored: bool,
}

impl RemoveWatch {
    /// Polls a notification may still be listed after it was asked to go.
    pub const LOOKS: u8 = 2;

    /// The user asked for these to be removed (one id, or every id listed for "clear all").
    pub fn asked(&mut self, ids: impl IntoIterator<Item = u32>) {
        self.asked.extend(ids.into_iter().map(|i| (i, 0)));
    }

    /// A poll found these ids listed.
    pub fn polled(&mut self, listed: &[u32]) {
        let mut ignored = false;
        let mut works = false;
        self.asked.retain_mut(|(id, looks)| {
            if !listed.contains(id) {
                works = true;
                return false;
            }
            *looks += 1;
            if *looks >= Self::LOOKS {
                ignored = true;
                return false;
            }
            true
        });
        self.works |= works;
        // (once a removal has been seen to work, a late one that did not go is a program posting it again, not a refusal)
        if ignored && !self.works {
            self.ignored = true;
        }
    }

    /// Whether the x and "clear all" are still worth offering.
    pub fn offer(&self) -> bool {
        !self.ignored
    }

    /// Whether a removal is still waiting for a follow-up look.
    pub fn pending(&self) -> bool {
        !self.asked.is_empty()
    }
}

// ------------------------------------------------------------------ the hint

/// The shortest time between two reads for the dot, how long after the last change in the folder the read waits (one toast touches
/// the folder in several writes), and how long a burst of changes may keep the read waiting.
pub const HINT_MIN_GAP: Duration = Duration::from_secs(3);
pub const HINT_SETTLE: Duration = Duration::from_millis(800);
pub const HINT_BURST_CAP: Duration = Duration::from_secs(3);
/// The longest gap the reads slow down to while the folder keeps changing and the count does not (see [`HintTimer::read_done`]).
pub const HINT_MAX_GAP: Duration = Duration::from_secs(60);
/// How long after a read that wrote to the notification folder its own folder-change echo is ignored (covers `watch_dir`'s 300 ms
/// debounce / 1.5 s burst cap and Windows' flush tail; measured ~350 ms on affected builds, issue 824).
pub const HINT_ECHO_BASE: Duration = Duration::from_secs(2);
/// The longest echo-ignore window when a folder keeps waking up after unchanged reads.
pub const HINT_ECHO_MAX: Duration = Duration::from_secs(30);
/// Consecutive unchanged reads on a self-writing build before background hint reads stop until the panel opens (issue 824).
/// Intentional last-resort circuit breaker: if Windows keeps rewriting the database past the 30 s echo window, pausing the
/// bell count until the user opens the panel is better than looping disk writes in the background forever.
pub const HINT_LOOP_STOP: u32 = 6;

/// What [`HintTimer::read_done`] noticed about the folder, for one line in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintNotice {
    None,
    /// The read itself modified the notification database files; its own folder-change echoes are now ignored.
    SelfWriteEchoIgnored,
    /// The folder kept changing without the count changing (no synchronous write seen); reads slowed down.
    SlowedDown,
    /// A self-writing folder still kept triggering unchanged reads past the echo window; hint reads stopped until the panel opens.
    Stopped,
}

/// How the open notification panel's reader waits between readings when no user action arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelWait {
    /// Poll again after this duration (made-up mode, pending removal confirmation, waiting for access, or no folder watch).
    Poll(Duration),
    /// Wait until the folder-change timer is due, or indefinitely when `None` (zero idle reads).
    Until(Option<Instant>),
}

/// Decides how the open panel's reader waits between readings. Pure: tested without Windows.
///
/// WHY (issue 824): polling `GetNotificationsAsync(Toast)` every 2 s while the panel is open makes Windows' notification service
/// rewrite `wpndatabase.db*` on every poll on affected builds (~8 MB per notification per call, hundreds of MB when dozens are
/// listed). Once access is granted and the list has been read, the open panel waits on the notification folder watch (with the same
/// self-echo guard as the dot) instead of polling on a timer.
pub fn panel_wait(fake: bool, removal_pending: bool, access: Option<Access>, hinted: bool, self_writes: bool, due: Option<Instant>, poll: Duration) -> PanelWait {
    if fake || removal_pending || !access.is_some_and(Access::may_read) {
        return PanelWait::Poll(poll);
    }
    if hinted {
        return PanelWait::Until(due);
    }
    if self_writes {
        return PanelWait::Until(None);
    }
    PanelWait::Poll(poll)
}

/// When the read of a burst of changes is made: [`HINT_SETTLE`] after the last change, but not later than [`HINT_BURST_CAP`] after the
/// first one, and never before [`HINT_MIN_GAP`] has passed since the last read. The last rule wins over the other two, so a burst
/// that comes soon after a read can never make two reads closer than the gap.
pub fn read_at(last_read: Option<Instant>, first_hint: Instant, last_hint: Instant) -> Instant {
    read_after_gap(HINT_MIN_GAP, last_read, first_hint, last_hint)
}

/// [`read_at`] with a gap of its own between two reads.
fn read_after_gap(gap: Duration, last_read: Option<Instant>, first_hint: Instant, last_hint: Instant) -> Instant {
    let earliest = last_read.map_or(first_hint, |t| t + gap);
    (last_hint + HINT_SETTLE).min(first_hint + HINT_BURST_CAP).max(earliest)
}

/// What the dot's worker (and the open panel's folder watch) has been told and when it should read. Pure: the worker feeds it the time.
#[derive(Clone, Copy, Debug, Default)]
pub struct HintTimer {
    /// The first and the last change of the burst waiting to be read.
    burst: Option<(Instant, Instant)>,
    /// The bell's panel is open: it reads the list itself, so the folder's changes are not read a second time.
    paused: bool,
    /// The panel reported a reading while paused, so closing it does not need an extra read of the same list.
    told_while_paused: bool,
    /// Reads in a row, each made for a change in the folder, that found the count it had before.
    idle_reads: u32,
    /// Observed at least once that our own `GetNotificationsAsync` call modified the notification folder (issue 824).
    self_writes: bool,
    /// Folder changes arriving before this instant are our own read's echo and are dropped.
    ignore_until: Option<Instant>,
    /// A change was dropped as an echo: when the window ends, the count is looked at once (see [`HintTimer::late_look`]).
    missed: Option<Instant>,
    /// Hard stop when a self-writing folder still kept waking up past the echo window.
    stopped: bool,
}

impl HintTimer {
    /// The folder changed.
    pub fn hint(&mut self, now: Instant) {
        if let Some(until) = self.ignore_until.filter(|until| now < *until) {
            if !self.paused && !self.stopped {
                self.missed = Some(until);
            }
            return;
        }
        self.queue_read(now);
    }

    // Reading the list can cause a folder change (#824), but it cannot display a new banner.
    fn banner(&mut self, now: Instant) {
        self.queue_read(now);
    }

    fn queue_read(&mut self, now: Instant) {
        if self.paused || self.stopped {
            return;
        }
        match &mut self.burst {
            Some((_, last)) => *last = now,
            None => self.burst = Some((now, now)),
        }
    }

    /// The open panel reported a fresh reading: closing it later will not need a redundant read, and if the list was not empty any
    /// lingering folder-change echo from the panel's own read is ignored.
    pub fn panel_told(&mut self, now: Instant, has_items: bool) {
        if self.paused {
            self.told_while_paused = true;
        }
        self.idle_reads = 0;
        self.stopped = false;
        if has_items {
            let until = now + self.echo_window();
            self.ignore_until = Some(self.ignore_until.map_or(until, |prev| prev.max(until)));
        }
    }

    /// The panel opened or closed. Opening drops what was waiting (the panel's own reading covers it); closing asks for one read
    /// only when the panel closed before reporting a reading of its own.
    pub fn set_paused(&mut self, paused: bool, now: Instant) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        self.missed = None;
        if paused {
            self.burst = None;
            self.told_while_paused = false;
        } else {
            self.idle_reads = 0;
            self.stopped = false;
            if !std::mem::take(&mut self.told_while_paused) {
                self.ignore_until = None;
                self.hint(now);
            }
        }
    }

    /// When to read, or `None` when nothing is waiting.
    pub fn due(&self, last_read: Option<Instant>) -> Option<Instant> {
        self.burst.map(|(first, last)| read_after_gap(self.gap(), last_read, first, last))
    }

    /// When to look at the count once more because a change inside the echo window was dropped. Such a change is not always an echo: a
    /// notification read in its own program a few seconds after it came was dropped as one, and the bell kept its number with an
    /// empty list (Discord, 2027-01-02). The look must not write to the folder, or it would bring the loop of issue 824 back.
    pub fn late_look(&self) -> Option<Instant> {
        self.missed
    }

    /// The late look is made (or a read has answered it).
    pub fn late_look_done(&mut self) {
        self.missed = None;
    }

    /// The shortest time between two reads now: [`HINT_MIN_GAP`], doubled for each read in a row that found nothing new, up to
    /// [`HINT_MAX_GAP`].
    pub fn gap(&self) -> Duration {
        (HINT_MIN_GAP * 2u32.pow(self.idle_reads.min(5))).min(HINT_MAX_GAP)
    }

    /// How long after a read its own folder-change echo is ignored.
    pub fn echo_window(&self) -> Duration {
        let shift = if self.self_writes { self.idle_reads } else { self.idle_reads.saturating_sub(2) };
        (HINT_ECHO_BASE * 2u32.pow(shift.min(4))).min(HINT_ECHO_MAX)
    }

    /// Whether our own reads have been observed writing to the notification folder on this machine.
    pub fn self_writes(&self) -> bool {
        self.self_writes
    }

    /// The read finished at `finished`; `changed`: it found another count/list than before; `wrote_self`: the notification database
    /// files changed while the read itself was running.
    ///
    /// WHY (issue 824: with rustyfiles' panel on and notifications in the list, Windows' notification service wrote ~8 MB per listed
    /// toast on every `GetNotificationsAsync(Toast)` call on affected builds, e.g. 26200 / 26300, modifying `wpndatabase.db` and
    /// `wpndatabase.db-wal` synchronously before returning). Slowing down to once a minute only reduced the loop to ~60 writes/hour
    /// forever. Dropping folder-change echoes that arrive within [`HintTimer::echo_window`] after a self-writing read breaks the
    /// feedback loop on the first read (zero idle writes) while still noticing real notifications arriving afterwards; if a build
    /// still loops past the adaptive echo window, hint reads stop altogether until the panel is opened.
    pub fn read_done(&mut self, changed: bool, finished: Instant, wrote_self: bool) -> HintNotice {
        self.burst = None;
        self.missed = None;
        let first_self_write = wrote_self && !self.self_writes;
        if wrote_self {
            self.self_writes = true;
        }
        if changed {
            self.idle_reads = 0;
        } else {
            self.idle_reads = self.idle_reads.saturating_add(1);
        }
        if wrote_self || self.idle_reads >= 2 {
            let until = finished + self.echo_window();
            self.ignore_until = Some(self.ignore_until.map_or(until, |prev| prev.max(until)));
        } else {
            self.ignore_until = None;
        }
        // Intentional trade-off (issue 824): once six unchanged reads slip past the echo window on a self-writing build,
        // stop updating the bell count in the background until the user opens the panel rather than keep writing to the disk.
        if self.self_writes && !self.stopped && self.idle_reads >= HINT_LOOP_STOP {
            self.stopped = true;
            return HintNotice::Stopped;
        }
        if first_self_write {
            return HintNotice::SelfWriteEchoIgnored;
        }
        if !self.self_writes && self.idle_reads == 3 {
            return HintNotice::SlowedDown;
        }
        HintNotice::None
    }
}

// ------------------------------------------------------------------ the clock (Windows)

/// 1601-01-01 to 1970-01-01, seconds.
const EPOCH_GAP_SECS: i64 = 11_644_473_600;

/// Seconds since 1970 from a Windows tick count (100 ns since 1601), as `DateTime.UniversalTime` and `FILETIME` have it.
pub fn unix_from_ticks(ticks: i64) -> i64 {
    ticks.div_euclid(10_000_000) - EPOCH_GAP_SECS
}

/// Now, seconds since 1970 (UTC).
pub fn now_unix() -> i64 {
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    let ft = unsafe { GetSystemTimeAsFileTime() };
    unix_from_ticks((i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime))
}

/// The local date and time of a moment (the user's time zone at that moment, daylight saving included).
pub fn local_clock(unix: i64) -> Option<crate::dock::clock::ClockTime> {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (unix + EPOCH_GAP_SECS).checked_mul(10_000_000).filter(|t| *t >= 0)?;
    let ft = FILETIME { dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(crate::dock::clock::ClockTime {
        year: local.wYear,
        month: local.wMonth as u8,
        day: local.wDay as u8,
        hour: local.wHour as u8,
        minute: local.wMinute as u8,
        second: local.wSecond as u8,
        millisecond: local.wMilliseconds,
    })
}

/// The local calendar day of a moment, as a day count (for [`ago`]). 0 when the moment cannot be converted.
pub fn local_day(unix: i64) -> i64 {
    local_clock(unix).map_or(0, |t| crate::dock::calendar::days_from_civil(i32::from(t.year), t.month, t.day))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(id: u32, app_id: &str, app: &str, created: i64) -> Toast {
        Toast { id, app_id: app_id.into(), app: app.into(), title: format!("t{id}"), body: String::new(), created }
    }

    #[test]
    fn only_a_granted_access_reads_the_list_and_nothing_asks() {
        assert_eq!(access_of(RawAccess::Allowed), Access::Granted);
        assert_eq!(access_of(RawAccess::Denied), Access::Denied);
        assert_eq!(access_of(RawAccess::Unspecified), Access::NotAsked);
        assert_eq!(access_of(RawAccess::Failed), Access::Unavailable);
        assert!(Access::Granted.may_read());
        for a in [Access::Denied, Access::NotAsked, Access::Unavailable] {
            assert!(!a.may_read(), "{a:?}");
            assert!(!dot_visible(a, 5), "no dot without access: {a:?}");
        }
        assert!(dot_visible(Access::Granted, 1));
        assert!(!dot_visible(Access::Granted, 0));
    }

    #[test]
    fn the_bell_counts_only_what_the_panel_can_show() {
        assert_eq!(readable_count([Some(1), None, Some(2)].into_iter()), 2);
        assert_eq!(readable_count([None, None].into_iter()), 0);
        assert_eq!(readable_count(std::iter::empty::<Option<u32>>()), 0);
    }

    #[test]
    fn zero_content_toasts_and_blank_leading_elements_are_skipped() {
        // Edge toast with only newlines and tabs has no visible text.
        assert_eq!(toast_texts(["\n\t\t\t".into(), "\n\t\t".into()]), None);
        assert_eq!(toast_texts(Vec::<String>::new()), None);
        // Leading whitespace-only elements do not leave an empty title above real text.
        assert_eq!(
            toast_texts(["\n\t".into(), "  Title  ".into(), "   ".into(), " Body ".into()]),
            Some(("Title".into(), "Body".into()))
        );
        assert_eq!(toast_texts(["Only title".into()]), Some(("Only title".into(), String::new())));
        // Character clamping handles multi-byte Turkish characters without splitting UTF-8.
        let long_title = "ş".repeat(MAX_TITLE + 20);
        let long_body = "ğ".repeat(MAX_BODY + 20);
        let (t, b) = toast_texts([long_title, long_body]).unwrap();
        assert_eq!(t.chars().count(), MAX_TITLE);
        assert_eq!(b.chars().count(), MAX_BODY);
    }

    /// The call that makes Windows show a consent prompt must not be in this module's code (it may be named in a comment, which is
    /// why the check looks at the call with its opening bracket).
    #[test]
    fn the_call_that_asks_for_consent_is_never_made() {
        for (name, src) in [
            ("mod.rs", include_str!("mod.rs")),
            ("listener.rs", include_str!("listener.rs")),
            ("hint.rs", include_str!("hint.rs")),
            ("activate.rs", include_str!("activate.rs")),
        ] {
            let code: String = src.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
            // (built from two halves so that this test does not contain the name itself)
            let ask = ["Request", "AccessAsync("].concat();
            assert!(!code.contains(&ask), "{name} calls the consent API");
        }
    }

    #[test]
    fn the_made_up_list_is_a_real_test_of_the_panel_and_is_off_unless_asked_for() {
        assert_eq!(parse_fake("many"), Some(Fake::Many));
        assert_eq!(parse_fake("arriving"), Some(Fake::Arriving));
        assert_eq!(parse_fake(" Denied "), Some(Fake::Denied));
        assert_eq!(parse_fake("notasked"), Some(Fake::NotAsked));
        assert_eq!(parse_fake("empty"), Some(Fake::Empty));
        assert_eq!(parse_fake(""), None);
        assert_eq!(parse_fake("1"), None);
        let now = 1_800_000_000;
        let list = fake_toasts(now);
        let groups = group(&list);
        assert_eq!(groups.len(), 3, "three programs");
        assert!(list.iter().all(|t| t.app_id.is_empty()), "a click starts nothing");
        let mut ids: Vec<u32> = list.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), list.len());
        // every age bucket the panel words is in it
        let kinds: Vec<Ago> = list.iter().map(|t| ago(now - t.created, local_day(now), local_day(t.created))).collect();
        assert!(kinds.contains(&Ago::Now) && kinds.iter().any(|k| matches!(k, Ago::Minutes(_))) && kinds.iter().any(|k| matches!(k, Ago::Hours(_))));
        assert!(kinds.contains(&Ago::Yesterday) || kinds.contains(&Ago::Date));
        assert!(list.iter().any(|t| t.body.lines().count() > 3), "a body that gets cut");
        assert!(list.iter().any(|t| t.title.chars().count() > 60), "a title that gets cut");
        assert!(list.iter().any(|t| t.body.is_empty()));
    }

    #[test]
    fn a_toast_never_shows_its_text_in_debug_output() {
        let t = Toast { id: 7, app_id: "a".into(), app: "App".into(), title: "SECRET-TITLE".into(), body: "SECRET-BODY".into(), created: 0 };
        let shown = format!("{t:?} {:?}", Snapshot { access: Access::Granted, toasts: vec![t.clone()], remove_refused: false });
        assert!(!shown.contains("SECRET"), "{shown}");
        assert!(shown.contains("#7"));
    }

    #[test]
    fn notifications_are_grouped_by_program_newest_first() {
        let list = vec![
            toast(1, "chat", "Chat", 100),
            toast(2, "mail", "Mail", 300),
            toast(3, "chat", "Chat", 200),
            toast(4, "news", "News", 250),
            toast(5, "mail", "Mail", 50),
        ];
        let g = group(&list);
        // mail has the newest (300), news next (250), chat last (200)
        assert_eq!(g.iter().map(|g| g.app.as_str()).collect::<Vec<_>>(), ["Mail", "News", "Chat"]);
        assert_eq!(g[0].items, vec![1, 4], "mail: id 2 (300) then id 5 (50)");
        assert_eq!(g[2].items, vec![2, 0], "chat: id 3 (200) then id 1 (100)");
        assert_eq!(draw_order(&list, &g), vec![2, 5, 4, 3, 1]);
        // every item exactly once
        let mut all: Vec<usize> = g.iter().flat_map(|g| g.items.clone()).collect();
        all.sort_unstable();
        assert_eq!(all, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn the_order_does_not_depend_on_how_windows_listed_them() {
        let a = vec![toast(1, "x", "X", 100), toast(2, "x", "X", 100), toast(3, "y", "Y", 100)];
        let mut b = a.clone();
        b.reverse();
        let order = |l: &[Toast]| draw_order(l, &group(l));
        assert_eq!(order(&a), order(&b), "equal times: the later id is the newer");
        assert_eq!(order(&a), vec![3, 2, 1]);
        // a group is its program's id, not its name; without an id, the name (any case) stands in
        let l = vec![toast(1, "", "Photos", 10), toast(2, "", "photos", 20), toast(3, "p!app", "Photos", 30)];
        assert_eq!(group(&l).len(), 2);
        assert_eq!(group(&[]).len(), 0);
    }

    #[test]
    fn the_body_is_cut_to_three_lines_and_a_number_of_characters() {
        assert_eq!(clamp_text("a\nb\nc", 3, 100), "a\nb\nc");
        assert_eq!(clamp_text("a\nb\nc\nd", 3, 100), "a\nb\nc…", "a fourth line is cut and says so");
        assert_eq!(clamp_text("  a  \n\n  \r\nb\r\n", 3, 100), "a\nb", "blank lines and edge spaces go");
        assert_eq!(clamp_text("", 3, 100), "");
        assert_eq!(clamp_text("\n \n", 3, 100), "");
        assert_eq!(clamp_text("abcdefghij", 3, 5), "abcd…", "the length limit counts the ellipsis");
        assert_eq!(clamp_text("abcde", 3, 5), "abcde", "exactly the limit is not cut");
        // characters, not bytes: a Turkish text is not cut inside a letter
        assert_eq!(clamp_text("çğıöşü çğıöşü", 3, 7), "çğıöşü…");
        // no ellipsis after an ellipsis
        assert_eq!(clamp_text("a…\nb\nc\nd", 3, 100), "a…\nb\nc…");
        assert_eq!(clamp_text("a\nb", 1, 100), "a…");
        assert_eq!(body_lines("1\n2\n3\n4"), "1\n2\n3…");
        let long = "x".repeat(1000);
        assert_eq!(body_lines(&long).chars().count(), 240);
    }

    #[test]
    fn how_long_ago() {
        // today is day 100
        assert_eq!(ago(0, 100, 100), Ago::Now);
        assert_eq!(ago(59, 100, 100), Ago::Now);
        assert_eq!(ago(-30, 100, 100), Ago::Now, "a clock behind the notification's");
        assert_eq!(ago(60, 100, 100), Ago::Minutes(1));
        assert_eq!(ago(5 * 60 + 59, 100, 100), Ago::Minutes(5));
        assert_eq!(ago(3_599, 100, 100), Ago::Minutes(59));
        assert_eq!(ago(3_600, 100, 100), Ago::Hours(1));
        assert_eq!(ago(2 * 3_600 + 5, 100, 100), Ago::Hours(2));
        assert_eq!(ago(86_399, 100, 99), Ago::Hours(23), "three hours before midnight is still hours");
        assert_eq!(ago(86_400, 100, 99), Ago::Yesterday);
        assert_eq!(ago(30 * 3_600, 100, 99), Ago::Yesterday);
        assert_eq!(ago(49 * 3_600, 100, 98), Ago::Date);
        assert_eq!(ago(10 * 86_400, 100, 90), Ago::Date);
    }

    #[test]
    fn a_poll_that_found_the_same_list_changes_nothing() {
        let a = vec![toast(1, "x", "X", 1), toast(2, "y", "Y", 2)];
        let mut b = a.clone();
        b.reverse();
        assert!(diff(&a, &a).is_empty());
        assert!(diff(&a, &b).is_empty(), "only the order differs: nothing to redraw");
        assert!(diff(&[], &[]).is_empty());
    }

    #[test]
    fn what_was_added_removed_or_changed_is_told_apart() {
        let old = vec![toast(1, "x", "X", 1), toast(2, "y", "Y", 2), toast(3, "z", "Z", 3)];
        let mut new = vec![toast(2, "y", "Y", 2), toast(3, "z", "Z", 3), toast(4, "w", "W", 4)];
        new[1].title = "other".into();
        let d = diff(&old, &new);
        assert_eq!(d, Diff { added: vec![4], removed: vec![1], changed: vec![3] });
        assert!(!d.is_empty());
    }

    #[test]
    fn the_keyboard_cursor_stays_on_its_notification() {
        let old = [10, 11, 12, 13];
        // the list gained one in front and lost another: the cursor is where it was
        assert_eq!(keep_cursor(&old, Some(12), &[20, 10, 12, 13]), Some(12));
        // its own notification went: the one that followed it
        assert_eq!(keep_cursor(&old, Some(11), &[10, 12, 13]), Some(12));
        // the last went: the one before
        assert_eq!(keep_cursor(&old, Some(13), &[10, 11, 12]), Some(12));
        // the followers are gone too: the nearest earlier one
        assert_eq!(keep_cursor(&old, Some(11), &[10]), Some(10));
        // all of them replaced: the first of the new list
        assert_eq!(keep_cursor(&old, Some(11), &[30, 31]), Some(30));
        // nothing left
        assert_eq!(keep_cursor(&old, Some(11), &[]), None);
        // no cursor stays none (the panel does not take the keyboard on a poll)
        assert_eq!(keep_cursor(&old, None, &[10, 11]), None);
        // a cursor that was never in the list (stale) is dropped
        assert_eq!(keep_cursor(&old, Some(99), &[10]), None);
    }

    #[test]
    fn a_removal_that_is_ignored_takes_the_x_away_and_one_that_works_keeps_it() {
        let mut w = RemoveWatch::default();
        assert!(w.offer(), "before anything is tried");
        assert!(!w.pending());
        w.asked([5]);
        assert!(w.pending());
        w.polled(&[5, 6]);
        assert!(w.offer(), "one look is not enough: Windows may be a moment behind");
        assert!(w.pending(), "still waiting for its second look");
        w.polled(&[5, 6]);
        assert!(!w.offer(), "still listed after two looks: the call is ignored");
        assert!(!w.pending(), "settled");
        // a removal that goes
        let mut w = RemoveWatch::default();
        w.asked([5]);
        w.polled(&[6]);
        assert!(!w.pending(), "gone on the first look: no follow-up poll needed");
        w.polled(&[6]);
        assert!(w.offer());
        // once it has been seen to work, a notification that comes back is a program posting it again
        w.asked([6]);
        w.polled(&[6]);
        w.polled(&[6]);
        assert!(w.offer());
        // clear all asks for every listed id; one that went is proof enough
        let mut w = RemoveWatch::default();
        w.asked([1, 2, 3]);
        w.polled(&[2, 3]);
        w.polled(&[2, 3]);
        assert!(w.offer());
    }

    #[test]
    fn a_banner_can_prompt_a_read_while_we_ignore_our_own_folder_changes() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        t.read_done(true, b, true);
        t.hint(at(b, 100));
        assert_eq!(t.due(Some(b)), None);
        t.banner(at(b, 200));
        t.banner(at(b, 300));
        assert_eq!(t.due(Some(b)), Some(b + HINT_MIN_GAP));
        t.set_paused(true, at(b, 400));
        t.banner(at(b, 500));
        assert_eq!(t.due(Some(b)), None);
    }

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn the_hint_waits_for_the_folder_to_settle_and_never_reads_more_than_once_in_three_seconds() {
        let b = Instant::now();
        // no read before: settle after the change
        assert_eq!(read_at(None, at(b, 0), at(b, 0)), at(b, 800));
        // a read long ago: the same
        assert_eq!(read_at(Some(b), at(b, 20_000), at(b, 20_000)), at(b, 20_800));
        // a read 1 s ago: the rest of the 3 s
        assert_eq!(read_at(Some(b), at(b, 1_000), at(b, 1_000)), at(b, 3_000));
        // 2.5 s ago: 500 ms are left, less than the settle time
        assert_eq!(read_at(Some(b), at(b, 2_500), at(b, 2_500)), at(b, 3_300));
        // a burst that keeps going is read 3 s after it began, not for ever
        assert_eq!(read_at(None, at(b, 0), at(b, 2_900)), at(b, 3_000));
    }

    /// The case the first version got wrong: read at 0, a hint at 0.5 s, another at 1.0 s. The read was made at 1.8 s.
    #[test]
    fn a_second_hint_inside_the_wait_never_brings_the_read_closer_than_the_gap() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        t.hint(at(b, 500));
        assert_eq!(t.due(Some(b)), Some(at(b, 3_000)));
        t.hint(at(b, 1_000));
        assert_eq!(t.due(Some(b)), Some(at(b, 3_000)), "still not before 3 s since the read");
        for ms in (1_000..2_900).step_by(100) {
            t.hint(at(b, ms));
            assert!(t.due(Some(b)).unwrap() >= at(b, 3_000), "hint at {ms} ms");
        }
        assert_eq!(t.read_done(true, at(b, 3_000), false), HintNotice::None);
        assert_eq!(t.due(Some(b)), None, "nothing waits after the read");
    }

    /// Issue 824: a read that itself wrote to the notification database suppresses its own folder-change echo immediately so no
    /// follow-up read is scheduled at all, while a genuine notification arriving later still triggers one read.
    #[test]
    fn a_self_writing_read_ignores_its_own_echo_and_still_catches_later_notifications() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        assert_eq!(t.read_done(true, b, true), HintNotice::SelfWriteEchoIgnored);
        assert!(t.self_writes());
        // echo during the read or within the 2 s echo window is dropped
        t.hint(b);
        t.hint(at(b, 350));
        t.hint(at(b, 1_999));
        assert_eq!(t.due(Some(b)), None, "self-echoes never schedule another read");
        // a real notification arriving later is noticed at once
        t.hint(at(b, 5_000));
        assert_eq!(t.due(Some(b)), Some(at(b, 5_800)), "later change is read normally");
        // second self-writing read does not spam the log again
        assert_eq!(t.read_done(true, at(b, 6_000), true), HintNotice::None);
        t.hint(at(b, 6_400));
        assert_eq!(t.due(Some(at(b, 6_000))), None, "its echo is also dropped");
        // when the list becomes empty (wrote_self = false), no echo window blocks the next notification
        assert_eq!(t.read_done(true, at(b, 10_000), false), HintNotice::None);
        t.hint(at(b, 10_400));
        assert_eq!(t.due(Some(at(b, 10_000))), Some(at(b, 13_000)), "non-writing read keeps immediate responsiveness");
    }

    /// A notification read in its own program while our read's echo is ignored: the change is not read at once, and not lost either.
    #[test]
    fn a_change_inside_the_echo_window_is_looked_at_when_the_window_ends() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        t.read_done(true, b, true);
        assert_eq!(t.late_look(), None, "nothing was dropped yet");
        t.hint(at(b, 1_500));
        assert_eq!(t.due(Some(b)), None, "no full read: it would write again");
        assert_eq!(t.late_look(), Some(at(b, 2_000)));
        t.late_look_done();
        assert_eq!(t.late_look(), None, "one look, not a loop");
        // a full read answers it, and the open panel reads the list itself
        t.hint(at(b, 1_600));
        t.read_done(true, at(b, 1_700), false);
        assert_eq!(t.late_look(), None);
        t.read_done(true, at(b, 3_000), true);
        t.hint(at(b, 3_500));
        t.set_paused(true, at(b, 3_600));
        t.hint(at(b, 3_700));
        assert_eq!(t.late_look(), None);
    }

    /// Issue 824: if a self-writing build flushes later than 2 s, the echo window doubles up to 30 s and stops hint reads altogether
    /// if unchanged reads still repeat past that.
    #[test]
    fn a_late_self_write_widens_its_echo_window_and_eventually_stops() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        assert_eq!(t.read_done(true, b, true), HintNotice::SelfWriteEchoIgnored);
        assert_eq!(t.echo_window(), Duration::from_secs(2));
        // late flush at +3.5 s slips through the 2 s window, finds same count -> window grows to 4 s
        t.hint(at(b, 3_500));
        assert!(t.due(Some(b)).is_some());
        assert_eq!(t.read_done(false, at(b, 4_500), true), HintNotice::None);
        assert_eq!(t.echo_window(), Duration::from_secs(4));
        // next flush at +3.5 s after the second read is now dropped
        t.hint(at(b, 8_000));
        assert_eq!(t.due(Some(at(b, 4_500))), None, "caught by the 4 s window");
        // if unchanged self-writing reads keep happening past the window, hint reads stop completely at HINT_LOOP_STOP
        let mut stopped = false;
        let mut cursor = at(b, 100_000);
        for _ in 0..HINT_LOOP_STOP {
            if t.read_done(false, cursor, true) == HintNotice::Stopped {
                stopped = true;
            }
            cursor += Duration::from_secs(60);
        }
        assert!(stopped, "hard stop engages on persistent self-writing loop");
        t.hint(cursor + Duration::from_secs(3_600));
        assert_eq!(t.due(Some(cursor)), None, "stopped timer ignores further folder hints");
        // opening and closing the panel resets the stopped state (without a redundant read when the panel reported a count)
        t.set_paused(true, cursor + Duration::from_secs(3_610));
        t.panel_told(cursor + Duration::from_secs(3_611), true);
        t.set_paused(false, cursor + Duration::from_secs(3_620));
        assert_eq!(t.due(Some(cursor + Duration::from_secs(3_611))), None, "panel already told the count: no redundant read on close");
        t.hint(cursor + Duration::from_secs(3_630));
        assert!(t.due(Some(cursor + Duration::from_secs(3_611))).is_some(), "hints resume after the panel is used");
    }

    /// Issue 824 fallback: even when no synchronous write is seen, a folder that keeps changing while the count stays slows down
    /// and ignores short echoes once two unchanged reads happen in a row.
    #[test]
    fn a_folder_that_keeps_changing_while_the_count_stays_slows_the_reads_down() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        assert_eq!(t.gap(), HINT_MIN_GAP);
        let mut warned = 0;
        for i in 0..10u64 {
            if t.read_done(false, at(b, i * 1_000), false) == HintNotice::SlowedDown {
                warned += 1;
            }
        }
        assert_eq!(warned, 1, "said once");
        assert_eq!(t.gap(), HINT_MAX_GAP);
        // short echo after repeated unchanged reads is ignored; a later change still obeys the 60 s gap
        t.hint(at(b, 10_000));
        assert_eq!(t.due(Some(at(b, 9_000))), None, "inside adaptive echo window");
        t.hint(at(b, 40_000));
        assert_eq!(t.due(Some(at(b, 9_000))), Some(at(b, 69_000)), "a minute after the last read");
        assert_eq!(t.read_done(true, at(b, 69_000), false), HintNotice::None);
        assert_eq!(t.gap(), HINT_MIN_GAP, "a new count: every 3 s again");
        t.read_done(false, at(b, 75_000), false);
        t.set_paused(true, at(b, 76_000));
        t.set_paused(false, at(b, 77_000));
        assert_eq!(t.gap(), HINT_MIN_GAP, "the panel closing: every 3 s again");
    }

    #[test]
    fn the_hint_timer_is_silent_while_the_panel_is_open_and_skips_redundant_close_read_when_told() {
        let b = Instant::now();
        let mut t = HintTimer::default();
        t.hint(at(b, 100));
        t.set_paused(true, at(b, 200));
        assert_eq!(t.due(None), None, "what waited is dropped: the panel reads the list itself");
        t.hint(at(b, 300));
        t.hint(at(b, 400));
        assert_eq!(t.due(None), None, "changes while open read nothing");
        t.set_paused(true, at(b, 500));
        assert_eq!(t.due(None), None, "opening twice changes nothing");
        // closed before the panel ever reported a reading: one read after settle
        t.set_paused(false, at(b, 10_000));
        assert_eq!(t.due(Some(b)), Some(at(b, 10_800)), "closed without a panel reading: one read after the settle time");
        t.set_paused(false, at(b, 11_000));
        assert_eq!(t.due(Some(b)), Some(at(b, 10_800)), "closing twice does not ask again");
        // opened, panel reported a non-empty list, closed right after: no redundant read and panel's own echo is dropped
        t.set_paused(true, at(b, 20_000));
        t.panel_told(at(b, 20_200), true);
        t.set_paused(false, at(b, 20_400));
        assert_eq!(t.due(Some(at(b, 20_200))), None, "panel already told the count");
        t.hint(at(b, 20_600));
        assert_eq!(t.due(Some(at(b, 20_200))), None, "panel's own folder echo right after close is ignored");
        t.hint(at(b, 23_000));
        assert_eq!(t.due(Some(at(b, 20_200))), Some(at(b, 23_800)), "later real change is read");
    }

    #[test]
    fn open_panel_waits_on_folder_watch_instead_of_polling_when_access_is_granted() {
        let b = Instant::now();
        let poll = POLL_EVERY;
        // fake mode keeps polling so Fake::Arriving still ticks
        assert_eq!(panel_wait(true, false, Some(Access::Granted), true, true, None, poll), PanelWait::Poll(poll));
        // pending removal confirmation gets its follow-up poll
        assert_eq!(panel_wait(false, true, Some(Access::Granted), true, true, None, poll), PanelWait::Poll(poll));
        // waiting for permission (or failed initial read) keeps polling GetAccessStatus (writes 0 bytes)
        assert_eq!(panel_wait(false, false, Some(Access::Denied), true, false, None, poll), PanelWait::Poll(poll));
        assert_eq!(panel_wait(false, false, None, true, false, None, poll), PanelWait::Poll(poll));
        // normal open panel with folder watch: sleeps indefinitely when nothing changed, or until due
        assert_eq!(panel_wait(false, false, Some(Access::Granted), true, true, None, poll), PanelWait::Until(None));
        assert_eq!(panel_wait(false, false, Some(Access::Granted), true, false, Some(at(b, 5_000)), poll), PanelWait::Until(Some(at(b, 5_000))));
        // without a folder watch: never polls blindly on a self-writing build; polls on a non-writing build
        assert_eq!(panel_wait(false, false, Some(Access::Granted), false, true, None, poll), PanelWait::Until(None));
        assert_eq!(panel_wait(false, false, Some(Access::Granted), false, false, None, poll), PanelWait::Poll(poll));
    }

    #[test]
    fn removing_is_on_in_the_real_mode_unless_switched_off() {
        assert!(removal_enabled(None, None));
        assert!(removal_enabled(None, Some("")));
        assert!(removal_enabled(None, Some("1")));
        assert!(!removal_enabled(None, Some("0")));
        assert!(!removal_enabled(None, Some(" Off ")));
        assert!(removal_enabled(Some(Fake::Many), None), "the made-up list is in memory");
        for f in [Fake::Empty, Fake::Denied, Fake::NotAsked] {
            assert!(!removal_enabled(Some(f), None));
        }
    }

    #[test]
    fn the_x_is_offered_only_for_a_readable_list_that_is_not_refused() {
        let list = vec![toast(1, "x", "X", 1)];
        let ok = Snapshot { access: Access::Granted, toasts: list.clone(), remove_refused: false };
        assert!(ok.removal_offered());
        assert!(!Snapshot { remove_refused: true, ..ok.clone() }.removal_offered());
        assert!(!Snapshot { toasts: vec![], ..ok.clone() }.removal_offered());
        assert!(!Snapshot { access: Access::Denied, ..ok }.removal_offered());
    }

    #[test]
    fn a_notification_without_a_time_has_no_age() {
        assert_eq!(age_of(0, 1_000, 100, || panic!("not asked for an unknown time")), None);
        assert_eq!(age_of(-5, 1_000, 100, || panic!("not asked")), None);
        assert_eq!(age_of(940, 1_000, 100, || 100), Some(Ago::Minutes(1)));
    }

    #[test]
    fn a_poll_that_failed_is_not_an_empty_list() {
        let list = Snapshot { access: Access::Granted, toasts: vec![toast(5, "x", "X", 10), toast(6, "y", "Y", 20)], remove_refused: false };
        let (mut w, mut last) = (RemoveWatch::default(), None);
        assert_eq!(take_turn(Some(list.clone()), &mut w, false, true, &mut last).map(|s| s.toasts.len()), Some(2));
        assert_eq!(take_turn(Some(list.clone()), &mut w, false, true, &mut last), None, "the same list tells nobody");
        // the user asks for 5 to go; then reads fail: nothing is told, nothing is learnt
        w.asked([5]);
        for _ in 0..3 {
            assert_eq!(take_turn(None, &mut w, false, true, &mut last), None, "a failed read tells nobody (the panel keeps its list)");
        }
        assert_eq!(last.as_ref().map(|s| s.toasts.len()), Some(2), "the last good reading is kept");
        // so a removal that Windows then ignores is still caught: the failed reads must not have counted as "it is gone"
        assert!(take_turn(Some(list.clone()), &mut w, false, true, &mut last).is_none());
        let told = take_turn(Some(list.clone()), &mut w, false, true, &mut last).map(|s| s.remove_refused);
        assert_eq!(told, Some(true), "listed after two real looks: the x is withdrawn");
        // removing off: always refused
        let (mut w, mut last) = (RemoveWatch::default(), None);
        assert_eq!(take_turn(Some(list), &mut w, false, false, &mut last).map(|s| s.remove_refused), Some(true));
    }

    #[test]
    fn windows_ticks_become_unix_seconds() {
        // 1970-01-01 in ticks
        assert_eq!(unix_from_ticks(116_444_736_000_000_000), 0);
        assert_eq!(unix_from_ticks(116_444_736_000_000_000 + 10_000_000 * 86_400), 86_400);
        assert_eq!(unix_from_ticks(116_444_736_000_000_000 - 10_000_000), -1);
    }

    #[test]
    fn read_worker_count_scales_and_caps() {
        for n in [0, 1, 15] {
            assert_eq!(read_worker_count(n), 1, "small list ({n}) stays sequential");
        }
        assert_eq!(read_worker_count(16), 2);
        assert_eq!(read_worker_count(64), 8);
        assert_eq!(read_worker_count(103), 8);
        assert_eq!(read_worker_count(500), 8);
    }

    #[test]
    fn already_gone_notifications_do_not_hide_remove_buttons() {
        assert!(!batch_refused(0, 0, 0));
        // only ERROR_NOT_FOUND (0x80070490): item was already gone, not refused
        assert!(!batch_refused(1, 0, 0));
        // partial success: removal still works
        assert!(!batch_refused(3, 1, 2));
        // nothing succeeded and a real error occurred: refuse
        assert!(batch_refused(2, 0, 1));
        assert_eq!(HR_NOT_FOUND as u32, 0x80070490);
    }

    #[test]
    fn remove_burst_debounces_and_caps_at_max_wait() {
        let base = Instant::now();
        assert_eq!(remove_burst_due(None), None);
        // Single click settles after REMOVE_SETTLE.
        assert_eq!(remove_burst_due(Some((base, base))), Some(base + REMOVE_SETTLE));
        // Second click 150 ms later extends the settle window.
        let second = base + Duration::from_millis(150);
        assert_eq!(remove_burst_due(Some((base, second))), Some(second + REMOVE_SETTLE));
        // Click at 600 ms is capped at REMOVE_MAX_WAIT (750 ms) from the first click.
        let late = base + Duration::from_millis(600);
        assert_eq!(remove_burst_due(Some((base, late))), Some(base + REMOVE_MAX_WAIT));
    }

    /// Read-only: the clock functions agree with each other.
    #[test]
    fn the_local_day_of_now_is_the_calendar_day_of_the_local_clock() {
        let now = now_unix();
        assert!(now > 1_700_000_000, "{now}");
        let t = local_clock(now).expect("local time");
        let cal = crate::dock::calendar::today();
        // (the two clocks are read a moment apart; across midnight they may differ by one day)
        let d = local_day(now) - cal.days();
        assert!(d.abs() <= 1, "{t:?} {cal:?}");
        // (24 hours before is the day before, or two days before on the day a clock change makes a day 23 hours long)
        let back = local_day(now) - local_day(now - 86_400);
        assert!((1..=2).contains(&back), "{back}");
    }
}
