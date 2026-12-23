//! A letter belongs to one private rcd generation. Only that helper can
//! unmount it. Windows' drive list alone never proves ownership.
use super::{Accounts, CloudError, MANAGER, Manager, REQUEST, RcClient, Request, current};
use crate::prompt::{self, Button, Choice, Kind};
use crate::{status_center, t};
use anyhow::{Result, bail, ensure};
use gpui::{App, AppContext, Window};
use rf_core::hyperdrive::CloudPath;
use rf_win::{drives, fileops::Tracker};
use serde_json::Value;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    Disable,
    Idle,
    Quit,
    Restart,
    SignOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Opening,
    Mounted,
    Checking,
    Waiting(u64),
    Force(u64),
}

struct Drive {
    name: String,
    letter: char,
    read_only: bool,
    phase: Phase,
    uncertain: bool,
}

pub(super) struct Drives {
    pub(super) probed: bool,
    pub(super) available: bool,
    items: Vec<Drive>,
    after: Option<End>,
}

impl Default for Drives {
    fn default() -> Self { Self::new() }
}

impl Drives {
    pub(super) const fn new() -> Self {
        Self { probed: false, available: false, items: Vec::new(), after: None }
    }

    pub(super) fn active(&self) -> bool { !self.items.is_empty() }

    fn reserved(&self) -> u32 {
        self.items.iter().filter_map(|d| drives::letter_bit(d.letter)).fold(0, |m, b| m | b)
    }

    fn can_mount(&self) -> bool {
        self.available && self.after.is_none() && !self.items.iter().any(|d| d.phase == Phase::Opening)
    }
}

// Probing an optional driver must not hold up the account list or startup.
pub(super) fn probe(cx: &mut App) {
    let generation = {
        let mut state = MANAGER.lock();
        if state.drives.probed || !matches!(state.accounts, Accounts::Ready(_)) { return; }
        state.drives.probed = true;
        state.generation
    };
    cx.spawn(async move |cx| {
        let available = cx.background_spawn(async { drives::winfsp_installed() }).await;
        {
            let mut state = MANAGER.lock();
            if state.generation != generation { return; }
            state.drives.available = available;
        }
        cx.update(|cx| cx.refresh_windows());
    }).detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Control {
    generation: u64,
    pub letter: Option<char>,
    phase: Option<Phase>,
}

fn action(state: &Manager, name: &str) -> Option<Control> {
    if !state.enabled || state.changing { return None; }
    let generation = state.generation;
    if let Some(d) = state.drives.items.iter().find(|d| d.name == name) {
        return Some(Control { generation, letter: Some(d.letter), phase: Some(d.phase) });
    }
    if !state.drives.can_mount() || state.configuring { return None; }
    state.authorize(generation, &CloudPath::root(name)?).ok()?;
    Some(Control { generation, letter: None, phase: None })
}

pub(crate) fn control(name: &str) -> Option<Control> {
    action(&MANAGER.lock(), name)
}

pub(crate) fn extra_rows(accounts: &Accounts) -> Vec<String> {
    MANAGER.lock().drives.items.iter()
        .filter(|d| !matches!(accounts, Accounts::Ready(names) if names.contains(&d.name)))
        .map(|d| d.name.clone()).collect()
}

fn title() -> &'static str { t!("hyperdrive sürücüsü") }
fn mount_label() -> &'static str { t!("Sürücü olarak bağla") }
fn unmount_label() -> &'static str { t!("Sürücüyü ayır") }
fn force_label() -> &'static str { t!("Yine de ayır") }
fn unavailable() -> &'static str { t!("hyperdrive sürücüsü bağlanamadı. WinFsp kurulumunu ve sürücü harfini kontrol edin.") }
fn failure() -> &'static str { t!("hyperdrive sürücüsü ayrılamadı. Açık dosyaları kapatıp yeniden deneyin.") }

impl Control {
    pub fn busy(self) -> bool {
        matches!(self.phase, Some(Phase::Opening | Phase::Checking | Phase::Force(_)))
    }

    pub fn label(self, name: &str) -> String {
        let label = match self.phase {
            None => mount_label(),
            Some(Phase::Opening) => t!("Bağlanıyor…"),
            Some(Phase::Waiting(_)) => force_label(),
            Some(Phase::Checking | Phase::Force(_)) => t!("Bağlantı kesiliyor…"),
            Some(Phase::Mounted) => unmount_label(),
        };
        match self.letter {
            Some(letter) => format!("{label} · {name} ({letter}:)"),
            None => format!("{label} · {name}"),
        }
    }

    pub fn click(self, name: &str, window: &mut Window, cx: &mut App) {
        if control(name) != Some(self) { return; }
        let generation = self.generation;
        let name = name.to_owned();
        match self.phase {
            None => choose(generation, name, window, cx),
            Some(Phase::Mounted) => drain(generation, &name, cx),
            Some(Phase::Waiting(n)) => {
                let text = t!("{n} dosya henüz yüklenmedi. Şimdi ayırırsanız bu değişiklikler kaybolabilir.");
                let warning = format!("{}\n{}", self.label(&name), text.replace("{n}", &n.to_string()));
                prompt::show(title(), Some(warning), None, vec![
                    Button::new(t!("Bekle"), Kind::Primary, |_, _, _| Ok(())),
                    Button::new(force_label(), Kind::Danger, move |_, _, cx| {
                        let mut state = MANAGER.lock();
                        if action(&state, &name) == Some(self)
                            && let Some(d) = state.drives.items.iter_mut().find(|d| d.name == name) {
                            d.phase = Phase::Force(n);
                        }
                        drop(state);
                        cx.refresh_windows();
                        Ok(())
                    }),
                ], window, cx);
            }
            _ => {}
        }
    }
}

fn selected(input: &str, free: &[char]) -> Option<char> {
    let input = input.trim();
    let mut chars = input.strip_suffix(':').unwrap_or(input).chars();
    let letter = chars.next()?.to_ascii_uppercase();
    (chars.next().is_none() && free.contains(&letter)).then_some(letter)
}

fn suggested(preferred: Option<char>, free: &[char]) -> Option<char> {
    preferred.filter(|c| free.contains(c)).or_else(|| free.first().copied())
}

fn choose(generation: u64, name: String, window: &mut Window, cx: &mut App) {
    let owner = window.window_handle();
    let reserved = MANAGER.lock().drives.reserved();
    cx.spawn(async move |cx| {
        let free = cx.background_spawn(async move { drives::free_mount_letters(reserved) }).await;
        let _ = owner.update(cx, |_, window, cx| {
            if current(generation).is_err() || prompt::active_id(cx).is_some() { return; }
            let saved = cx.global::<crate::settings::Settings>().hyperdrive_letters.get(&name).copied();
            let Some(preferred) = suggested(saved, &free) else {
                return prompt::notice(title(), t!("Boş sürücü harfi yok.").into(), window, cx);
            };
            let access = Rc::new(Cell::new(0));
            let choice = Choice {
                label: t!("İzin").into(), options: vec![t!("Okuma ve yazma").into(), t!("Salt okunur").into()],
                selected: access.clone(),
            };
            let letters = free.iter().map(char::to_string).collect::<Vec<_>>().join(" ");
            let message = format!("{name}\n{} · {letters}", t!("Boş sürücü harfleri"));
            prompt::show_with(mount_label(), Some(message), Some((preferred.to_string(), t!("Sürücü harfi").into())), vec![choice], vec![
                Button::new(t!("Bağla"), Kind::Primary, move |input, _, cx| {
                    let letter = selected(&input.unwrap_or_default(), &free)
                        .ok_or_else(|| t!("Listeden boş bir sürücü harfi girin.").to_string())?;
                    start(generation, name.clone(), letter, access.get() == 1, cx)
                }),
                Button::cancel(),
            ], window, cx);
        });
    }).detach();
}

fn start(generation: u64, name: String, letter: char, read_only: bool, cx: &mut App) -> Result<(), String> {
    {
        let mut state = MANAGER.lock();
        if action(&state, &name) != Some(Control { generation, letter: None, phase: None })
            || state.drives.items.iter().any(|d| d.letter == letter) {
            return Err(unavailable().into());
        }
        state.drives.items.push(Drive { name: name.clone(), letter, read_only, phase: Phase::Opening, uncertain: false });
    }
    let account = name.clone();
    let id = status_center::start_with_id(cx, format!("{} · {name} ({letter}:)", mount_label()), move |tracker| {
        mount(generation, &account, letter, read_only, &tracker)
    }, Some(Box::new(move |ok, cx| {
        {
            let mut state = MANAGER.lock();
            if state.generation != generation { return; }
            state.drives.items.retain(|d| d.letter != letter || ok || d.uncertain);
            if let Some(d) = state.drives.items.iter_mut().find(|d| d.letter == letter) {
                d.phase = Phase::Mounted;
            }
        }
        if ok {
            crate::settings::update(cx, |s| { s.hyperdrive_letters.insert(name, letter); });
            reconcile(generation, cx);
        }
        changed(generation, cx);
    })));
    if id == 0 {
        MANAGER.lock().drives.items.retain(|d| d.letter != letter);
        return Err(unavailable().into());
    }
    status_center::mark_cloud(cx, id);
    cx.refresh_windows();
    Ok(())
}

fn call(client: &RcClient, request: Request<'_>) -> Result<Value, CloudError> {
    call_within(client, request, REQUEST)
}

fn call_within(client: &RcClient, request: Request<'_>, timeout: Duration) -> Result<Value, CloudError> {
    current(client.generation)?;
    let bytes = client.post(request, timeout)?;
    current(client.generation)?;
    let reply: Value = serde_json::from_slice(&bytes).map_err(|_| CloudError::InvalidReply)?;
    if !reply.is_object() || reply.get("error").is_some() { return Err(CloudError::InvalidReply); }
    Ok(reply)
}

fn listed(reply: &Value, letter: char) -> Option<bool> {
    let points = reply.get("mountPoints")?;
    if points.is_null() { return Some(false); }
    for entry in points.as_array()? {
        let point = entry.as_str().or_else(|| entry.get("MountPoint").or_else(|| entry.get("mountPoint"))?.as_str())?;
        if point.eq_ignore_ascii_case(&format!("{letter}:")) { return Some(true); }
    }
    Some(false)
}

fn mount(generation: u64, name: &str, letter: char, read_only: bool, tracker: &Tracker) -> Result<bool> {
    let failed = || anyhow::anyhow!(unavailable());
    ensure!(super::program().is_some() && drives::winfsp_installed(), "{}", unavailable());
    ensure!(rf_win::helper::watch_session(), "{}", unavailable());
    let client = super::connect().map_err(|_| failed())?;
    ensure!(client.generation == generation && client.list_remotes(None).is_ok_and(|v| v.iter().any(|n| n == name)), "{}", unavailable());
    let attempt = {
        let state = MANAGER.lock();
        state.authorize(generation, &CloudPath::root(name).ok_or_else(failed)?).map_err(|_| failed())?;
        state.attempt.clone().ok_or_else(failed)?
    };
    // Two writable rcd processes must never share the same VFS cache.
    if !read_only && attempt.cache_lock.get().is_none() {
        let lock = std::fs::File::options().write(true).create(true).truncate(false)
            .open(super::data_dir().ok_or_else(failed)?.join("mount.lock")).map_err(|_| failed())?;
        lock.try_lock().map_err(|_| anyhow::anyhow!(t!("Başka bir hyperdrive oturumu yazma önbelleğini kullanıyor.")))?;
        let _ = attempt.cache_lock.set(lock);
    }
    ensure!(drives::free_mount_letters(0).contains(&letter), "{}", unavailable());
    if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
    let result = call(&client, Request::Mount(name, letter, read_only));
    if result.as_ref().is_ok_and(|v| v["mountPoint"] == format!("{letter}:")) { return Ok(true); }
    if matches!(result, Err(CloudError::Denied | CloudError::Missing | CloudError::Unsupported)) {
        return Err(failed());
    }
    // A lost response can leave a writable drive. Query only our own helper,
    // never submit the mount a second time or infer success from a DOS letter.
    match call(&client, Request::Mounts).ok().and_then(|v| listed(&v, letter)) {
        Some(true) => Ok(true),
        Some(false) if matches!(result, Err(CloudError::InvalidReply)) => Err(failed()),
        _ => {
            let mut state = MANAGER.lock();
            if state.generation == generation && let Some(d) = state.drives.items.iter_mut().find(|d| d.letter == letter) {
                d.uncertain = true;
            }
            bail!("{}", t!("hyperdrive sürücüsünün durumu doğrulanamadı. Ayırmayı yeniden deneyin."))
        }
    }
}

// The queue includes uploads in progress. The two snapshots can straddle
// completion of a file, so use the larger count instead of adding them.
fn pending(stats: &Value, queue: &Value, read_only: bool) -> Option<u64> {
    if read_only && stats.get("diskCache").is_none() && queue.get("queue").is_none() { return Some(0); }
    let queued = match queue.get("queue")? {
        Value::Null => 0,
        Value::Array(items) => items.len() as u64,
        _ => return None,
    };
    if read_only && stats.get("diskCache").is_none() { return Some(queued); }
    let cache = &stats["diskCache"];
    let total = cache["uploadsQueued"].as_u64()?.checked_add(cache["uploadsInProgress"].as_u64()?)?;
    Some(total.max(queued).max(cache["erroredFiles"].as_u64()?))
}

fn uploads(client: &RcClient, name: &str, read_only: bool, deadline: Instant) -> Option<u64> {
    let stats = call_within(client, Request::VfsStats(name), super::remaining(deadline).ok()?).ok()?;
    let queue = call_within(client, Request::VfsQueue(name), super::remaining(deadline).ok()?).ok()?;
    pending(&stats, &queue, read_only)
}

// A second empty sample catches writes reaching the queue during the first
// check. A warning about a different number of files is no longer consent.
fn may_unmount(phase: &mut Phase, count: u64, quiet: bool) -> bool {
    let force = *phase == Phase::Force(count);
    *phase = if count == 0 || force { Phase::Checking } else { Phase::Waiting(count) };
    force || count == 0 && quiet
}

fn drain(generation: u64, name: &str, cx: &mut App) {
    let (letter, read_only, uncertain) = {
        let mut state = MANAGER.lock();
        if state.generation != generation { return; }
        let Some(d) = state.drives.items.iter_mut().find(|d| d.name == name && d.phase == Phase::Mounted) else { return };
        d.phase = Phase::Checking;
        (d.letter, d.read_only, d.uncertain)
    };
    let account = name.to_owned();
    let id = status_center::start_with_id(cx, format!("{} · {name} ({letter}:)", unmount_label()), move |tracker| {
        unmount(generation, &account, letter, read_only, uncertain, &tracker)
    }, Some(Box::new(move |ok, cx| {
        {
            let mut state = MANAGER.lock();
            if state.generation != generation { return; }
            if ok {
                state.drives.items.retain(|d| d.letter != letter);
            } else {
                state.drives.after = None;
                if let Some(d) = state.drives.items.iter_mut().find(|d| d.letter == letter) {
                    d.phase = Phase::Mounted;
                }
            }
        }
        if ok && !uncertain { crate::workspace::release_drive(letter, cx); }
        changed(generation, cx);
    })));
    if id == 0 {
        let mut state = MANAGER.lock();
        state.drives.after = None;
        if let Some(d) = state.drives.items.iter_mut().find(|d| d.letter == letter) { d.phase = Phase::Mounted; }
        return;
    }
    status_center::mark_cloud(cx, id);
    cx.refresh_windows();
}

fn unmount(generation: u64, name: &str, letter: char, read_only: bool, uncertain: bool, tracker: &Tracker) -> Result<bool> {
    let failed = || anyhow::anyhow!(failure());
    let attempt = MANAGER.lock().attempt.clone().ok_or_else(failed)?;
    let client = attempt.ready.get().and_then(|r| r.as_ref().ok()).ok_or_else(failed)?;
    ensure!(client.generation == generation, "{}", failure());
    if !attempt.alive() {
        let _ = super::connect();
        return Err(failed());
    }
    if uncertain {
        match call(client, Request::Mounts).ok().and_then(|v| listed(&v, letter)) {
            Some(true) => {}
            Some(false) => return Ok(true),
            None => return Err(failed()),
        }
    }
    let mut peak = 0;
    let mut quiet = false;
    loop {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let count = uploads(client, name, read_only, Instant::now() + REQUEST).ok_or_else(failed)?;
        let proceed = {
            let mut state = MANAGER.lock();
            ensure!(state.generation == generation, "{}", failure());
            let d = state.drives.items.iter_mut().find(|d| d.letter == letter && d.name == name).ok_or_else(failed)?;
            may_unmount(&mut d.phase, count, read_only || quiet)
        };
        if proceed { break; }
        quiet = count == 0;
        if count > 0 {
            let left = count.min(u32::MAX as u64) as u32;
            peak = peak.max(left);
            (tracker.on_progress)(peak, peak - left, Some(format!("{} · {count}", t!("Yüklenmeyi bekleyen hyperdrive dosyaları"))));
        }
        std::thread::sleep(Duration::from_millis(750));
    }
    if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
    if call(client, Request::Unmount(letter)).is_err() {
        // If both replies were lost, recheck ownership on the next attempt
        // before asking for a VFS that may already have gone away.
        match call(client, Request::Mounts).ok().and_then(|v| listed(&v, letter)) {
            Some(false) => {}
            present => {
                let mut state = MANAGER.lock();
                if state.generation == generation && let Some(d) = state.drives.items.iter_mut().find(|d| d.letter == letter) {
                    d.uncertain = present.is_none();
                }
                return Err(failed());
            }
        }
    }
    Ok(true)
}

pub(super) fn reconcile(generation: u64, cx: &mut App) {
    let removed = {
        let state = MANAGER.lock();
        if state.generation != generation { return; }
        let Accounts::Ready(names) = &state.accounts else { return };
        state.drives.items.iter().filter(|d| !names.contains(&d.name)).map(|d| d.name.clone()).collect::<Vec<_>>()
    };
    for name in removed { drain(generation, &name, cx); }
}

// Defer the caller's action before it can invalidate the helper. The last
// successful unmount resumes it. Cancel and errors leave the switch on.
pub(crate) fn defer(end: End, cx: &mut App) -> bool {
    let (generation, names) = {
        let mut state = MANAGER.lock();
        if !state.drives.active() { return false; }
        if state.drives.after.is_none() || end == End::Quit {
            state.drives.after = Some(end);
        }
        (state.generation, state.drives.items.iter().map(|d| d.name.clone()).collect::<Vec<_>>())
    };
    for name in names { drain(generation, &name, cx); }
    true
}

fn changed(generation: u64, cx: &mut App) {
    crate::workspace::refresh_places_everywhere(cx);
    cx.refresh_windows();
    let (active, end) = {
        let mut state = MANAGER.lock();
        if state.generation != generation { return; }
        if state.drives.active() { (true, state.drives.after) } else { (false, state.drives.after.take()) }
    };
    if !active || end.is_none() { rf_win::helper::clear_session_reason(); }
    let Some(end) = end else { return };
    if active {
        defer(end, cx);
        return;
    }
    match end {
        End::Disable => crate::settings::update(cx, |s| s.hyperdrive_enabled = false),
        End::Idle if !crate::workspace::any_main_window(cx) => crate::quit_when_idle(cx),
        End::Quit => crate::background::quit_all(cx),
        End::Restart => crate::restart(cx),
        End::SignOut | End::Idle => {}
    }
}

// Windows gives the whole process only a few seconds. Check the private
// helper on the session worker without holding any UI or manager lock.
fn session_check(ending: bool) -> Option<String> {
    let (attempt, drives) = {
        let state = MANAGER.lock();
        if !state.drives.active() { return None; }
        let drives = state.drives.items.iter().map(|d| (d.name.clone(), d.letter, d.read_only, d.phase)).collect::<Vec<_>>();
        (state.attempt.clone()?, drives)
    };
    if !attempt.alive() { return None; }
    let client = attempt.ready.get()?.as_ref().ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut total = 0u64;
    let mut unknown = false;
    for (name, letter, read_only, phase) in drives {
        if ending {
            // WM_ENDSESSION also follows an explicit Windows override.
            if phase != Phase::Opening && let Ok(left) = super::remaining(deadline) {
                let _ = call_within(client, Request::Unmount(letter), left);
            }
        } else if !read_only {
            match uploads(client, &name, false, deadline) {
                Some(n) => total = total.saturating_add(n),
                None => unknown = true,
            }
        }
    }
    if total > 0 {
        Some(t!("hyperdrive {n} dosya yüklüyor").replace("{n}", &total.to_string()))
    } else if unknown {
        Some(t!("hyperdrive bekleyen yüklemeleri doğrulayamadı.").into())
    } else {
        None
    }
}

pub(crate) fn guard_sign_out(cx: &mut App) {
    use futures::StreamExt;
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    rf_win::helper::set_session_check(move |ending| {
        let reason = session_check(ending)?;
        let _ = tx.unbounded_send(());
        Some(reason)
    });
    cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            cx.update(|cx| {
                if !defer(End::SignOut, cx) { rf_win::helper::clear_session_reason(); }
            });
        }
    }).detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_usable_installed_enabled_accounts_offer_mount_with_winfsp() {
        let mut state = Manager::default();
        for enabled in [false, true] {
            for installed in [false, true] {
                for available in [false, true] {
                    state.enabled = enabled;
                    state.drives.available = available;
                    state.accounts = if installed {
                        Accounts::Ready(vec!["Work".to_string(), "C".to_string()].into())
                    } else { Accounts::Hidden };
                    assert_eq!(action(&state, "Work").is_some(), enabled && installed && available);
                    assert_eq!(action(&state, "work"), None);
                    assert_eq!(action(&state, "C"), None);
                }
            }
        }
        state.changing = true;
        assert_eq!(action(&state, "Work"), None);
    }

    #[test]
    fn ownership_survives_account_removal_but_not_a_restarted_helper() {
        let mut state = Manager { enabled: true, ..Default::default() };
        state.drives.available = true;
        state.publish(0, Ok(vec!["Work".to_string(), "Home".to_string()].into()));
        let original = action(&state, "Work").unwrap();
        state.drives.items.push(Drive { name: "Work".into(), letter: 'Y', read_only: false, phase: Phase::Opening, uncertain: false });
        assert!(action(&state, "Work").unwrap().busy());
        assert_eq!(action(&state, "Home"), None);
        state.drives.items[0].phase = Phase::Mounted;
        state.publish(0, Ok(vec!["Home".to_string()].into()));
        assert_eq!(action(&state, "Work").unwrap().letter, Some('Y'));
        assert_eq!(state.drives.reserved(), 1 << 24);
        state.drives.after = Some(End::Disable);
        assert_eq!(action(&state, "Home"), None);
        state.invalidate();
        assert!(!state.drives.active());
        state.publish(1, Ok(vec!["Work".to_string()].into()));
        state.drives.available = true;
        let next = action(&state, "Work").unwrap();
        assert_ne!(original, next);
        assert_eq!(next.letter, None);
    }

    #[test]
    fn the_saved_letter_must_still_be_free() {
        let free = ['Z', 'W', 'D'];
        assert_eq!(suggested(None, &free), Some('Z'));
        assert_eq!(suggested(Some('W'), &free), Some('W'));
        assert_eq!(suggested(Some('Y'), &free), Some('Z'));
        assert_eq!(suggested(Some('W'), &[]), None);
        assert_eq!(selected(" w: ", &free), Some('W'));
        for input in ["", "C", "Z::", "A:", "D:/", "*", "WZ", "İ", "Work:"] {
            assert_eq!(selected(input, &free), None);
        }
    }

    #[test]
    fn mounts_use_an_explicit_network_letter_and_account_root() {
        let (method, body, _) = Request::Mount("Work", 'Z', false).parts();
        assert_eq!(method, "mount/mount");
        assert_eq!(body, json!({"fs":"Work:", "mountPoint":"Z:", "network_mode":true,
            "volname":"hyperdrive-Z", "read_only":false, "vfs_cache_mode":"writes"}));
        let read = Request::Mount("Work", 'Y', true).parts().1;
        assert_eq!(read["read_only"], true);
        assert_eq!(read["vfs_cache_mode"], "off");
        for (request, method, body) in [
            (Request::Mounts, "mount/listmounts", json!({})),
            (Request::VfsStats("Work"), "vfs/stats", json!({"fs":"Work:"})),
            (Request::VfsQueue("Work"), "vfs/queue", json!({"fs":"Work:"})),
            (Request::Unmount('Z'), "mount/unmount", json!({"mountPoint":"Z:"})),
        ] {
            let (path, payload, _) = request.parts();
            assert_eq!((path, payload), (method, body));
        }
        assert_eq!(listed(&json!({"mountPoints":[{"MountPoint":"Z:"}]}), 'Z'), Some(true));
        assert_eq!(listed(&json!({"mountPoints":["Y:"]}), 'Z'), Some(false));
        assert_eq!(listed(&json!({"mountPoints":[{}]}), 'Z'), None);
        assert_eq!(listed(&json!({}), 'Z'), None);
    }

    #[test]
    fn pending_counts_uploads_once_and_never_assumes_a_failed_read_is_empty() {
        let stats = json!({"diskCache":{"uploadsQueued":1,"uploadsInProgress":1,"erroredFiles":0}});
        let queue = json!({"queue":[{"uploading":false},{"uploading":true}]});
        let idle = json!({"diskCache":{"uploadsQueued":0,"uploadsInProgress":0,"erroredFiles":0}});
        let empty = json!({"queue":null});
        assert_eq!(pending(&stats, &queue, false), Some(2));
        assert_eq!(pending(&idle, &queue, false), Some(2));
        assert_eq!(pending(&stats, &empty, false), Some(2));
        assert_eq!(pending(&idle, &empty, false), Some(0));
        assert_eq!(pending(&json!({}), &empty, false), None);
        assert_eq!(pending(&idle, &json!({}), false), None);
        assert_eq!(pending(&idle, &json!({"queue":"unknown"}), false), None);
        assert_eq!(pending(&json!({"fs":"Work:"}), &json!({}), true), Some(0));
        let mut retry = idle;
        retry["diskCache"]["erroredFiles"] = json!(1);
        assert_eq!(pending(&retry, &empty, false), Some(1));
    }

    #[test]
    fn unmount_waits_for_an_empty_queue_or_a_current_warning() {
        let mut phase = Phase::Checking;
        assert!(!may_unmount(&mut phase, 3, false));
        assert_eq!(phase, Phase::Waiting(3));
        assert!(!may_unmount(&mut phase, 1, false));
        assert!(!may_unmount(&mut phase, 0, false));
        assert!(may_unmount(&mut phase, 0, true));
        phase = Phase::Force(2);
        assert!(!may_unmount(&mut phase, 4, false));
        assert_eq!(phase, Phase::Waiting(4));
        phase = Phase::Force(4);
        assert!(may_unmount(&mut phase, 4, false));
    }
}
