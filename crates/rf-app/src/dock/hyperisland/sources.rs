//! Where HyperIsland's phase-1 alerts come from: the output volume (`sysstatus::audio`), the laptop panel's brightness and the user's
//! volume and media keys (`sysstatus::hyperwatch`). Every callback runs on a thread of its own and only sends a line to the Dock's
//! thread; a source that never answers simply shows nothing.
//!
//! A change of the volume shows only when the user caused it ([`user_caused`]): a volume or media key, or a turn of the wheel over the
//! right island's volume symbol ([`note_user_change`]), at most [`USER_WINDOW_MS`] before. A program's own change (a game, a call
//! ducking the music) shows nothing. The control centre's sliders do not count: the open panel shows the value already (as on the
//! iPhone, where the Control Center's slider brings no volume pop-up). A volume key beside another shell shows nothing here because
//! that shell already shows its own volume bar (issue 2698).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::StreamExt as _;
use gpui::*;
use rf_win::dock::hyperisland::{Activity, LockKey, TransferState, pipe};
use rf_win::sysstatus::bluetooth::Device;
use rf_win::sysstatus::power::BatterySnapshot;
use rf_win::shellhost::appcmd::{Shell, shell_now};
use rf_win::sysstatus::media::{self, Artwork, MediaSession, MediaSnapshot, Timeline, Transport};
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::model::IconSource;
use rf_win::sysstatus::{Subscription, audio, bluetooth, hyperwatch, power};

use super::Event;

/// How long after a key (or our own control) a change of the volume still counts as the user's.
pub const USER_WINDOW_MS: u64 = 600;

/// Whether a change at `now_ms` is the user's, the last key (or our own control) having been at `last_key_ms`. Pure.
pub fn user_caused(last_key_ms: Option<u64>, now_ms: u64) -> bool {
    last_key_ms.is_some_and(|k| now_ms >= k && now_ms - k <= USER_WINDOW_MS)
}

fn clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// What the user last did that can change the volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserChange {
    /// A volume or media key went down.
    Key,
    /// The wheel turned over the right island volume symbol.
    Dock,
}

/// When the user last pressed a volume or media key (+1 so that 0 means never).
static LAST_KEY: AtomicU64 = AtomicU64::new(0);

/// When the user last changed the volume from the Dock (+1 so that 0 means never).
static LAST_DOCK: AtomicU64 = AtomicU64::new(0);

/// The user changed the volume from the Dock: the change that follows is theirs.
pub fn note_user_change() {
    LAST_DOCK.store(clock_ms() + 1, Ordering::Relaxed);
}

/// When the Dock last turned the displays' brightness (+1 so that 0 means never).
static LAST_DOCK_BRIGHTNESS: AtomicU64 = AtomicU64::new(0);

/// The brightness was turned from the Dock, which shows the level itself: the change that follows is not shown here again.
pub fn note_dock_brightness() {
    LAST_DOCK_BRIGHTNESS.store(clock_ms() + 1, Ordering::Relaxed);
}

fn note_key() {
    LAST_KEY.store(clock_ms() + 1, Ordering::Relaxed);
}

fn stored_time(value: u64) -> Option<u64> {
    match value {
        0 => None,
        t => Some(t - 1),
    }
}

fn last_key() -> Option<u64> {
    stored_time(LAST_KEY.load(Ordering::Relaxed))
}

fn last_change(now_ms: u64) -> Option<UserChange> {
    let key = last_key().filter(|t| user_caused(Some(*t), now_ms));
    let dock = stored_time(LAST_DOCK.load(Ordering::Relaxed)).filter(|t| user_caused(Some(*t), now_ms));
    match (key, dock) {
        (Some(k), Some(d)) if d >= k => Some(UserChange::Dock),
        (Some(_), _) => Some(UserChange::Key),
        (None, Some(_)) => Some(UserChange::Dock),
        (None, None) => None,
    }
}

/// Whether HyperIsland should show this volume change; `keys_ours`: rustyfiles takes the volume keys, so the shell shows nothing for
/// them (`dock_hide_volume_popup`). Pure.
pub fn volume_alert(change: Option<UserChange>, shell: Shell, keys_ours: bool) -> bool {
    match change {
        Some(UserChange::Dock) => true,
        Some(UserChange::Key) => keys_ours || shell == Shell::Nobody,
        None => false,
    }
}

/// Whether a brightness reading is news: not the first one (the state when the watch starts) and not the value it already had. Pure.
pub fn brightness_changed(before: Option<u32>, now: u32) -> bool {
    before.is_some_and(|b| b != now)
}

/// Whether HyperIsland shows a change of the panel's brightness, `shell` owning the shell window now. Explorer (or another shell)
/// shows its own brightness bar for the brightness keys, and both stood on top of each other (issue 4535), as the volume did before
/// issue 2698. Without one nobody else shows it. A change from Windows' Settings slider shows nothing beside a shell either: the
/// slider shows the value already. Pure.
pub fn brightness_alert(shell: Shell) -> bool {
    shell == Shell::Nobody
}

/// What a music session's change is news of: a new track (title or artist changed) always; pause or play only when the user pressed
/// a media key a moment before (a program pausing by itself, a call starting, is not shown). The first reading is not news. Pure.
pub fn music_alert(before: Option<&(String, String, bool)>, now: &MediaSession, user_key: bool) -> Option<Activity> {
    let b = before?;
    if now.title.is_empty() {
        return None;
    }
    let new_track = b.0 != now.title || b.1 != now.artist;
    let toggled = b.2 != now.playing && user_key;
    (new_track || toggled).then(|| music_of(now))
}

/// The playing session as the island's activity. A session with no title yet goes by the program's name. Pure.
pub fn music_of(now: &MediaSession) -> Activity {
    let title = if now.title.is_empty() { now.app.clone() } else { now.title.clone() };
    Activity::Music { title, artist: now.artist.clone(), app: now.app.clone(), playing: now.playing }
}

/// What the expanded music form needs of the session beside the activity's words: which program plays, which of the buttons it
/// allows, and where the track is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Player {
    pub can_previous: bool,
    pub can_next: bool,
    pub can_toggle: bool,
    pub app: String,
    pub aumid: String,
    /// How many programs have a media session, and which of them (from 0) this is.
    pub sources: usize,
    pub source: usize,
    pub can_seek: bool,
    pub playing: bool,
    /// None: the player tells no length (a live stream), so there is no bar.
    pub timeline: Option<Timeline>,
}

/// Pure.
pub fn player_of(s: &MediaSession, snap: &MediaSnapshot) -> Player {
    Player {
        app: s.app.clone(),
        aumid: snap.aumid.clone(),
        sources: snap.sources,
        source: snap.source,
        can_previous: s.can_previous,
        can_next: s.can_next,
        can_toggle: s.can_toggle,
        can_seek: s.can_seek,
        playing: s.playing,
        timeline: snap.timeline,
    }
}

/// The playing program's icon: its AppUserModelID, whether Windows was in its dark theme (a Store app can have another icon for the
/// light one), the picture once the shell has given it.
static APP_ICON: std::sync::Mutex<Option<(String, bool, Option<std::sync::Arc<Artwork>>)>> = std::sync::Mutex::new(None);
const APP_ICON_PX: u32 = 32;

/// The icon of the program `aumid`, when it is the one playing and it has been read.
pub fn app_icon(aumid: &str) -> Option<std::sync::Arc<Artwork>> {
    APP_ICON.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(id, ..)| id == aumid).and_then(|(.., a)| a.clone())
}

/// Another program plays, or the theme changed: its icon is read on a thread of its own (the shell may be slow) and the island drawn again.
fn keep_app_icon(aumid: &str, tx: &UnboundedSender<Event>) {
    let dark = rf_win::accent::system_is_dark();
    let mut kept = APP_ICON.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_some_and(|(id, was_dark, _)| id == aumid && *was_dark == dark) {
        return;
    }
    *kept = Some((aumid.to_string(), dark, None));
    drop(kept);
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let (aumid, tx) = (aumid.to_string(), tx.clone());
    let spawned = std::thread::Builder::new().name("rf-hypericon".into()).spawn(move || {
        let Ok(icon) = icon_bgra_chain(&[IconSource::Packaged(aumid.clone())], APP_ICON_PX) else { return };
        let art = std::sync::Arc::new(Artwork { size: APP_ICON_PX, bgra: icon.data, id: NEXT.fetch_add(1, Ordering::Relaxed) });
        if let Some(kept) = APP_ICON.lock().unwrap_or_else(|e| e.into_inner()).as_mut().filter(|(id, was_dark, _)| *id == aumid && *was_dark == dark) {
            kept.2 = Some(art);
            let _ = tx.unbounded_send(Event::Cover);
        }
    });
    if let Err(e) = spawned {
        log::warn!("hyperisland: the player's icon was not read: {e}");
    }
}

/// The click on the player's name or cover: its program comes forward.
pub fn open_player() {
    let Some(p) = player().filter(|p| !p.aumid.is_empty()) else { return };
    // (off the interface thread: listing the windows and starting a program both wait)
    let spawned = std::thread::Builder::new().name("rf-hyperopen".into()).spawn(move || media::open_player(&p.aumid));
    if let Err(e) = spawned {
        log::warn!("hyperisland: the player was not opened: {e}");
    }
}

/// The user jumped to `ms`: the bar stands there at once, not where the track was until the player says it moved.
pub fn sought(ms: u64) {
    if let Some(t) = PLAYER.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|p| p.timeline.as_mut()) {
        t.position_ms = ms.min(t.duration_ms);
        t.at = Instant::now();
    }
}

static PLAYER: std::sync::Mutex<Option<Player>> = std::sync::Mutex::new(None);

/// The session there is now (`None`: no program has one).
pub fn player() -> Option<Player> {
    PLAYER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn keep_player(p: Option<Player>) {
    *PLAYER.lock().unwrap_or_else(|e| e.into_inner()) = p;
}

/// Whether the lock keys are shown (their switch), read by the watch's thread.
static LOCK_KEYS: AtomicBool = AtomicBool::new(false);

/// The settings were read.
pub fn set_lock_keys(on: bool) {
    LOCK_KEYS.store(on, Ordering::Relaxed);
}

/// The looks at a lock's state after its key went down, ms after it: the hook hears of a key before Windows has flipped the lock.
const LOCK_LOOKS_MS: [u64; 2] = [40, 120];

/// Reads the lock a moment after its key and tells it; a second look corrects the first if the lock flipped late. Its own thread:
/// the watch's must not sleep.
fn tell_lock(vk: u16, tx: UnboundedSender<Event>) {
    let Some(key) = LockKey::of(vk) else { return };
    let spawned = std::thread::Builder::new().name("rf-hyperlock".into()).spawn(move || {
        let mut told = None;
        for wait in LOCK_LOOKS_MS {
            std::thread::sleep(std::time::Duration::from_millis(wait));
            let on = hyperwatch::lock_on(vk);
            if told != Some(on) {
                told = Some(on);
                let _ = tx.unbounded_send(Event::Push(Activity::LockKey { key, on }));
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("hyperisland: the lock key was not read: {e}");
    }
}

/// The low battery levels announced once each while the battery runs down (design, "My calls").
pub const LOW_AT: [u8; 2] = [20, 10];

/// The audio devices (headsets, speakers) that are connected in `now` and were not in `before`: each is announced once. Pure.
pub fn headset_connected(before: &[Device], now: &[Device]) -> Vec<Device> {
    let same = |a: &Device, b: &Device| match (&a.address, &b.address) {
        (Some(x), Some(y)) => x == y,
        _ => a.name == b.name,
    };
    now.iter().filter(|d| d.connected && d.audio && !before.iter().any(|b| b.connected && same(b, d))).cloned().collect()
}

/// What changed in the battery: the charger plugged in or pulled out, or the level running down past one of [`LOW_AT`] while on the
/// battery. `None` for the first reading (the state at the start is not news) and on a machine without a battery. Pure.
pub fn power_alert(before: Option<BatterySnapshot>, now: BatterySnapshot) -> Option<Activity> {
    let b = before?;
    if !now.present || !b.present {
        return None;
    }
    if b.on_ac != now.on_ac {
        return Some(Activity::Power { plugged: now.on_ac, charging: now.charging, percent: now.percent, low: false });
    }
    let (Some(was), Some(is)) = (b.percent, now.percent) else { return None };
    (!now.on_ac && LOW_AT.iter().any(|&at| was > at && is <= at)).then_some(Activity::Power { plugged: false, charging: false, percent: Some(is), low: true })
}

/// The cover of the track playing now, with the track's title: the island shows it in place of the music symbol when a music
/// activity has that title (不死's request on Discord, 2026-12-14). Windows hands the cover with the song; the media thread has it
/// decoded and cut down already.
static COVER: std::sync::Mutex<Option<(String, std::sync::Arc<Artwork>)>> = std::sync::Mutex::new(None);

/// The cover of the track titled `title`, when it is the one playing and it has one.
pub fn cover_for(title: &str) -> Option<std::sync::Arc<Artwork>> {
    COVER.lock().unwrap_or_else(|e| e.into_inner()).as_ref().filter(|(t, _)| t == title).map(|(_, a)| a.clone())
}

/// Keeps `now`'s cover; true when it is another one than before (by its number), or came or went.
fn keep_cover(now: &MediaSession) -> bool {
    let new = now.artwork.clone().map(|a| (now.title.clone(), a));
    let mut c = COVER.lock().unwrap_or_else(|e| e.into_inner());
    let key = |x: &Option<(String, std::sync::Arc<Artwork>)>| x.as_ref().map(|(t, a)| (t.clone(), a.id));
    let changed = key(&c) != key(&new);
    *c = new;
    changed
}

/// After how long a running operation shows: a quick copy does not flash the island.
pub const TRANSFER_AFTER_MS: u64 = 1200;

/// What HyperIsland knows of the Status Center's operations between two of its changes.
#[derive(Debug, Default)]
pub struct TransferWatch {
    /// The newest running operation and when it was first seen so (ms).
    seen: Option<(u64, u64)>,
    /// The operation the island shows, and its title (for its end).
    shown: Option<(u64, String)>,
}

/// The Status Center changed: `running` is its newest running operation (id, title, percent), `phase` tells what became of an
/// operation by its id. An operation that has run [`TRANSFER_AFTER_MS`] shows and goes on in its place; its end is news (done or
/// failed; a cancel by the user is not, it fades with its time); a failure of one that was seen running is news even if it was too
/// quick to show.
pub fn transfer_news(
    w: &mut TransferWatch,
    running: Option<(u64, String, Option<u32>)>,
    phase: impl Fn(u64) -> Option<crate::status_center::OpPhase>,
    now_ms: u64,
) -> Vec<Event> {
    use crate::status_center::OpPhase;
    let mut out = Vec::new();
    let newest = running.as_ref().map(|r| r.0);
    if let Some((id, title)) = w.shown.clone()
        && newest != Some(id)
    {
        w.shown = None;
        match phase(id) {
            Some(OpPhase::Done) => out.push(Event::Push(Activity::Transfer { title, fraction: Some(1.0), state: TransferState::Done })),
            Some(OpPhase::Failed(why)) => out.push(Event::Push(Activity::Transfer { title, fraction: None, state: TransferState::Failed(why) })),
            _ => {}
        }
    } else if let Some((id, _)) = w.seen
        && newest != Some(id)
        && let Some(OpPhase::Failed(why)) = phase(id)
    {
        out.push(Event::Push(Activity::Transfer { title: crate::t!("İşlem başarısız oldu").to_string(), fraction: None, state: TransferState::Failed(why) }));
    }
    match running {
        Some((id, title, pct)) => {
            let first = match w.seen {
                Some((s, at)) if s == id => at,
                _ => {
                    w.seen = Some((id, now_ms));
                    now_ms
                }
            };
            if now_ms.saturating_sub(first) >= TRANSFER_AFTER_MS {
                w.shown = Some((id, title.clone()));
                out.push(Event::Update(Activity::Transfer { title, fraction: pct.map(|p| p.min(100) as f32 / 100.0), state: TransferState::Running }));
            }
        }
        None => w.seen = None,
    }
    out
}

/// The subscriptions; dropping them stops every source.
pub struct Sources {
    _pipe: Option<pipe::Server>,
    _notices: Option<Task<()>>,
    _ops: Option<gpui::Subscription>,
    _audio: Subscription,
    _watch: Subscription,
    _power: Option<Subscription>,
    _bluetooth: Option<bluetooth::Bluetooth>,
    media: Option<media::Media>,
    _pump: Task<()>,
}

impl Sources {
    /// The next program that has a media session.
    pub fn next_source(&self) {
        if let Some(m) = &self.media {
            m.next_source();
        }
    }

    /// A jump within the track, from the expanded form's bar.
    pub fn seek(&self, ms: u64) {
        if let Some(m) = &self.media {
            m.seek(ms);
        }
    }

    /// Previous, play / pause or next, from the expanded music form.
    pub fn transport(&self, t: Transport) {
        if let Some(m) = &self.media {
            m.transport(t);
        }
    }
}

/// News from the Dock's islands (the keyboard language, a safe eject); nothing happens while HyperIsland is off.
pub fn push(a: Activity, cx: &mut App) {
    super::apply(Event::Push(a), cx);
}

/// Starts the sources; their news reaches `super::apply` on the Dock's thread.
/// When `volume_only` is true (shell mode with HyperIsland switched off), only volume changes and volume keys are watched.
pub fn start(cx: &mut App, volume_only: bool) -> Sources {
    // A slow frame must not leave a backlog of notices or delay the other sources.
    let (server, notices) = if volume_only {
        (None, None)
    } else {
        let (mut post, mut notices) = futures::channel::mpsc::channel(4);
        let server = pipe::serve(move |request| {
            let _ = post.try_send(request);
        });
        let notices = cx.spawn(async move |cx| {
            while let Some(request) = notices.next().await {
                cx.update(|cx| super::refresh_with_notice(Some(request), cx));
            }
        });
        (server, Some(notices))
    };
    let (tx, mut rx) = unbounded::<Event>();
    let audio_tx: UnboundedSender<Event> = tx.clone();
    // (the first reading is the state at the start, not a change: it is only remembered)
    let last = std::sync::Mutex::new(None::<(f32, bool)>);
    let audio_sub = audio::subscribe(move |snap| {
        if !snap.available {
            return;
        }
        let now = (snap.volume, snap.muted);
        let mut prev = last.lock().unwrap_or_else(|e| e.into_inner());
        let changed = prev.is_some_and(|p| p != now);
        *prev = Some(now);
        let change = last_change(clock_ms());
        if changed && change.is_some_and(|c| volume_alert(Some(c), shell_now(), crate::shell::keylayer::volume_keys_ours())) {
            let _ = audio_tx.unbounded_send(Event::Push(Activity::Volume { level: snap.volume, muted: snap.muted }));
        }
    });
    let power_sub = (!volume_only).then(|| {
        let power_tx = tx.clone();
        let last_power = std::sync::Mutex::new(None::<BatterySnapshot>);
        power::subscribe(move |now| {
            let mut prev = last_power.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = power_alert(*prev, now) {
                let _ = power_tx.unbounded_send(Event::Push(a));
            }
            *prev = Some(now);
        })
    });
    let bt_sub = (!volume_only).then(|| {
        let bt_tx = tx.clone();
        let last_devices = std::sync::Mutex::new(None::<Vec<Device>>);
        // (issue 3184: this one runs with nothing open, so it is not read every few seconds like the panel's)
        bluetooth::subscribe_paced(bluetooth::Pace::Background, move |snap| {
            let mut prev = last_devices.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(before) = prev.as_ref() {
                for d in headset_connected(before, &snap.devices) {
                    let _ = bt_tx.unbounded_send(Event::Push(Activity::Headset { name: d.name, battery: d.battery }));
                }
            }
            *prev = Some(snap.devices.clone());
        })
    });
    let media_watch = (!volume_only).then(|| {
        let media_tx = tx.clone();
        let last_track = std::sync::Mutex::new(None::<(String, String, bool)>);
        media::subscribe(move |snap| {
            let Some(now) = snap.session.as_ref() else {
                // (the player is gone: its buttons dim)
                keep_player(None);
                let _ = media_tx.unbounded_send(Event::Cover);
                return;
            };
            keep_player(Some(player_of(now, snap)));
            keep_app_icon(&snap.aumid, &media_tx);
            // (the cover first: a new track's activity finds it when it is drawn; a cover that comes later draws the island again)
            if keep_cover(now) {
                let _ = media_tx.unbounded_send(Event::Cover);
            }
            let mut prev = last_track.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(a) = music_alert(prev.as_ref(), now, user_caused(last_key(), clock_ms())) {
                let _ = media_tx.unbounded_send(Event::Push(a));
            }
            *prev = Some((now.title.clone(), now.artist.clone(), now.playing));
            // (after the news: a pause from the island's own button notes no key and is no news, yet the symbol has to follow it, and
            // the buttons the player allows may have changed)
            let _ = media_tx.unbounded_send(Event::Refresh(music_of(now)));
        })
    });
    let watch_tx = tx;
    // (Windows sends the panel's brightness once when the watch registers, and again with the same value at times: only a real change
    // is news)
    let last_brightness = std::sync::Mutex::new(None::<u32>);
    let watch = hyperwatch::start(move |signal| match signal {
        hyperwatch::Signal::UserKey => note_key(),
        hyperwatch::Signal::LockKey(vk) => {
            if !volume_only && LOCK_KEYS.load(Ordering::Relaxed) {
                tell_lock(vk, watch_tx.clone());
            }
        }
        hyperwatch::Signal::PanelBrightness(v) => {
            if volume_only {
                return;
            }
            let mut prev = last_brightness.lock().unwrap_or_else(|e| e.into_inner());
            if brightness_changed(*prev, v) && brightness_alert(shell_now()) && !user_caused(stored_time(LAST_DOCK_BRIGHTNESS.load(Ordering::Relaxed)), clock_ms()) {
                let _ = watch_tx.unbounded_send(Event::Push(Activity::Brightness { level: v as f32 / 100.0 }));
            }
            *prev = Some(v);
        }
    });
    let pump = cx.spawn(async move |cx| {
        // (it ends when the sources are dropped: their senders go with them)
        while let Some(event) = rx.next().await {
            cx.update(|cx| super::apply(event, cx));
        }
    });
    // the Status Center's operations: it tells of each change (a report, a pause, the end), and once a second while one runs
    let mut transfers = TransferWatch::default();
    let ops = if volume_only {
        None
    } else {
        cx.try_global::<crate::status_center::OpsGlobal>().map(|g| g.0.clone()).map(|ops| {
            cx.observe(&ops, move |ops, cx| {
                let o = ops.read(cx);
                let events = transfer_news(&mut transfers, o.newest_running(), |id| o.summary(id).map(|s| s.1), clock_ms());
                for e in events {
                    super::apply(e, cx);
                }
            })
        })
    };
    Sources { _pipe: server, _notices: notices, _ops: ops, _audio: audio_sub, _watch: watch, _power: power_sub, _bluetooth: bt_sub, media: media_watch, _pump: pump }
}

#[cfg(test)]
mod tests {
    use super::{TRANSFER_AFTER_MS, TransferWatch, UserChange, brightness_alert, brightness_changed, headset_connected, music_alert, power_alert, transfer_news, user_caused, volume_alert};
    use crate::dock::hyperisland::Event;
    use crate::status_center::OpPhase;

    fn run(id: u64, pct: u32) -> Option<(u64, String, Option<u32>)> {
        Some((id, format!("op {id}"), Some(pct)))
    }

    #[test]
    fn an_operation_shows_after_a_moment_and_its_end_is_news() {
        let mut w = TransferWatch::default();
        let running = |_| Some(OpPhase::Running);
        assert!(transfer_news(&mut w, run(1, 0), running, 0).is_empty(), "not at once");
        assert!(transfer_news(&mut w, run(1, 10), running, TRANSFER_AFTER_MS - 1).is_empty());
        let e = transfer_news(&mut w, run(1, 40), running, TRANSFER_AFTER_MS);
        assert_eq!(e, vec![Event::Update(Activity::Transfer { title: "op 1".into(), fraction: Some(0.4), state: TransferState::Running })]);
        let e = transfer_news(&mut w, None, |_| Some(OpPhase::Done), TRANSFER_AFTER_MS + 500);
        assert_eq!(e, vec![Event::Push(Activity::Transfer { title: "op 1".into(), fraction: Some(1.0), state: TransferState::Done })]);
        assert!(transfer_news(&mut w, None, |_| Some(OpPhase::Done), TRANSFER_AFTER_MS + 900).is_empty(), "the end is told once");
    }

    #[test]
    fn a_quick_operation_shows_nothing_unless_it_failed_and_a_cancel_is_no_news() {
        let mut w = TransferWatch::default();
        transfer_news(&mut w, run(1, 0), |_| Some(OpPhase::Running), 0);
        assert!(transfer_news(&mut w, None, |_| Some(OpPhase::Done), 300).is_empty(), "a quick copy does not flash");
        transfer_news(&mut w, run(2, 0), |_| Some(OpPhase::Running), 1000);
        let e = transfer_news(&mut w, None, |_| Some(OpPhase::Failed("disk full".into())), 1200);
        assert!(matches!(&e[..], [Event::Push(Activity::Transfer { state: TransferState::Failed(why), .. })] if why == "disk full"));
        transfer_news(&mut w, run(3, 0), |_| Some(OpPhase::Running), 5000);
        transfer_news(&mut w, run(3, 50), |_| Some(OpPhase::Running), 5000 + TRANSFER_AFTER_MS);
        assert!(transfer_news(&mut w, None, |_| Some(OpPhase::Cancelled), 9000).is_empty());
    }

    #[test]
    fn a_newer_operation_takes_over_after_its_own_moment() {
        let mut w = TransferWatch::default();
        transfer_news(&mut w, run(1, 0), |_| Some(OpPhase::Running), 0);
        transfer_news(&mut w, run(1, 20), |_| Some(OpPhase::Running), 2000);
        // a second copy starts: the island waits for it to run a moment too
        assert!(transfer_news(&mut w, run(2, 0), |_| Some(OpPhase::Running), 2500).is_empty());
        let e = transfer_news(&mut w, run(2, 30), |_| Some(OpPhase::Running), 2500 + TRANSFER_AFTER_MS);
        assert!(matches!(&e[..], [Event::Update(Activity::Transfer { state: TransferState::Running, .. })]));
    }
    use rf_win::shellhost::appcmd::Shell;
    use rf_win::sysstatus::media::MediaSession;

    fn track(title: &str, artist: &str, playing: bool) -> MediaSession {
        MediaSession { app: "Spotify".into(), title: title.into(), artist: artist.into(), playing, can_previous: true, can_next: true, can_toggle: true, can_seek: true, artwork: None }
    }

    #[test]
    fn the_island_keeps_what_the_session_allows_and_which_of_the_players_it_is() {
        let mut s = track("", "", false);
        s.can_next = false;
        let snap = rf_win::sysstatus::media::MediaSnapshot { sources: 3, source: 1, aumid: "Spotify.exe".into(), ..Default::default() };
        let p = super::player_of(&s, &snap);
        assert_eq!((p.sources, p.source, p.aumid.as_str(), p.can_next, p.can_previous), (3, 1, "Spotify.exe", false, true));
        assert!(matches!(super::music_of(&s), Activity::Music { title, .. } if title == "Spotify"), "no title yet: the program's name");
    }

    #[test]
    fn a_new_track_is_news_and_a_pause_only_after_a_key() {
        let was = ("Song".to_string(), "Band".to_string(), true);
        assert!(matches!(music_alert(Some(&was), &track("Next", "Band", true), false), Some(Activity::Music { .. })), "a new track");
        assert_eq!(music_alert(Some(&was), &track("Song", "Band", false), false), None, "paused by the program itself");
        assert!(music_alert(Some(&was), &track("Song", "Band", false), true).is_some(), "paused with the media key");
        assert_eq!(music_alert(None, &track("Song", "Band", true), true), None, "the first reading");
        assert_eq!(music_alert(Some(&was), &track("", "", true), true), None, "nothing playing");
    }

    #[test]
    fn only_a_real_brightness_change_is_news() {
        assert!(!brightness_changed(None, 70), "the reading at the start");
        assert!(!brightness_changed(Some(70), 70), "the same value again");
        assert!(brightness_changed(Some(70), 60));
        // issue 4535: beside Explorer (or another shell) its own brightness bar shows, ours would stand on it
        assert!(brightness_alert(Shell::Nobody));
        assert!(!brightness_alert(Shell::Explorer));
        assert!(!brightness_alert(Shell::Foreign));
    }
    use rf_win::dock::hyperisland::{Activity, TransferState};
    use rf_win::sysstatus::bluetooth::Device;
    use rf_win::sysstatus::power::from_status;

    fn dev(name: &str, connected: bool, audio: bool) -> Device {
        Device { name: name.into(), connected, audio, address: Some(format!("{:0>12}", name.len())), ..Default::default() }
    }

    #[test]
    fn a_headset_that_connects_is_announced_once() {
        let mouse = dev("Mouse", true, false);
        let before = vec![mouse.clone(), dev("Buds Pro", false, true)];
        let now = vec![mouse.clone(), dev("Buds Pro", true, true)];
        assert_eq!(headset_connected(&before, &now).iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Buds Pro"]);
        assert!(headset_connected(&now, &now).is_empty(), "the same list again: nothing");
        assert!(headset_connected(&[], &[dev("Mouse", true, false)]).is_empty(), "not a sound device");
    }

    #[test]
    fn the_charger_and_low_battery_are_announced_once_each() {
        // (ac_line 1 = plugged; battery_flag 0 = on battery, 8 = charging)
        let on_battery = |p: u8| from_status(0, 0, p, 0, 3600);
        let plugged = |p: u8| from_status(1, 8, p, 0, u32::MAX);
        assert_eq!(power_alert(Some(on_battery(40)), plugged(40)), Some(Activity::Power { plugged: true, charging: true, percent: Some(40), low: false }));
        assert_eq!(power_alert(Some(plugged(40)), on_battery(40)), Some(Activity::Power { plugged: false, charging: false, percent: Some(40), low: false }));
        let held = from_status(1, 0, 91, 0, u32::MAX);
        assert_eq!(power_alert(Some(on_battery(91)), held), Some(Activity::Power { plugged: true, charging: false, percent: Some(91), low: false }), "not filling");
        assert_eq!(power_alert(Some(on_battery(21)), on_battery(20)), Some(Activity::Power { plugged: false, charging: false, percent: Some(20), low: true }));
        assert_eq!(power_alert(Some(on_battery(20)), on_battery(19)), None);
        assert_eq!(power_alert(Some(on_battery(11)), on_battery(10)), Some(Activity::Power { plugged: false, charging: false, percent: Some(10), low: true }));
    }

    #[test]
    fn the_first_reading_announces_nothing() {
        assert_eq!(power_alert(None, from_status(1, 8, 50, 0, u32::MAX)), None);
        assert_eq!(power_alert(Some(from_status(0, 128, 0, 0, 0)), from_status(1, 128, 0, 0, 0)), None, "no battery");
    }

    #[test]
    fn a_volume_key_beside_another_shell_shows_only_that_shell_bar() {
        assert!(!volume_alert(Some(UserChange::Key), Shell::Explorer, false));
        assert!(volume_alert(Some(UserChange::Key), Shell::Explorer, true), "Windows' pop-up is put away: ours shows it");
        assert!(!volume_alert(Some(UserChange::Key), Shell::Foreign, false));
        assert!(volume_alert(Some(UserChange::Key), Shell::Nobody, false));
        assert!(volume_alert(Some(UserChange::Dock), Shell::Explorer, false));
        assert!(!volume_alert(None, Shell::Nobody, false));
    }

    #[test]
    fn only_changes_right_after_a_key_or_our_control_count() {
        assert!(user_caused(Some(1000), 1500));
        assert!(user_caused(Some(1000), 1600));
        assert!(!user_caused(Some(1000), 1700));
        assert!(!user_caused(None, 5000), "a program's own change shows nothing");
    }
}
