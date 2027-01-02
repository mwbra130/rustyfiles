//! The middle island's recent apps (`rf_win::dock::recents`, Settings › Dock, off by default): the one list of this process, read
//! from its file once on a worker and written on a worker, so that every monitor's island shows the same apps.
//!
//! WHAT IT COSTS. Nothing while the switch is off: nothing is read, noted or written. With it on, each refresh of an island notes
//! its running apps under a short lock (a dozen entries) and the file is written when an app came in, and at most once in
//! [`ORDER_WRITE_EVERY`] when only the order changed (the window in front changes all the time).

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rf_win::dock::DockItem;
use rf_win::dock::recents::{self, Noted, Recent};

/// How often a change of the order alone is written.
const ORDER_WRITE_EVERY: Duration = Duration::from_secs(60);
/// How often the remembered programs are looked for on the disk while the islands refresh.
const LOOK_EVERY: Duration = Duration::from_secs(5);

struct State {
    loaded: bool,
    list: Vec<Recent>,
    written: Option<Instant>,
    /// When the programs were last looked for on the disk ([`leave_out_gone`]).
    looked: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { loaded: false, list: Vec::new(), written: None, looked: None });

fn path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join(recents::FILE))
}

/// Reads the file the first time it is asked for. Blocks (disk): a worker thread.
pub fn ensure_loaded() {
    if STATE.lock().unwrap_or_else(|p| p.into_inner()).loaded {
        return;
    }
    let read = path().map(|p| recents::load(&p, |f| f.exists())).unwrap_or_default();
    let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
    if !st.loaded {
        st.loaded = true;
        // (an island may have noted apps while the file was being read: they are the newer ones)
        for r in read {
            if !st.list.iter().any(|k| k.key == r.key) {
                st.list.push(r);
            }
        }
        st.list.sort_by(|a, b| b.used_ms.cmp(&a.used_ms));
        st.list.truncate(recents::KEPT);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Whether a change is written now: an app that came in at once, a new order only when the last write is old enough. Pure.
fn writes_now(noted: Noted, since_last: Option<Duration>) -> bool {
    match noted {
        Noted::Nothing => false,
        Noted::Apps => true,
        Noted::Order => since_last.is_none_or(|d| d >= ORDER_WRITE_EVERY),
    }
}

/// `items` (the island's, as shaped by the settings) with the recent apps placed in, after their running apps were noted.
/// `elsewhere`: the keys of the apps that run on any monitor, so that an app running on another dock is not offered as recent.
/// Before the file is read nothing is placed (the next refresh has it).
pub fn with_recents(items: Vec<DockItem>, elsewhere: &[String], cx: &gpui::App) -> Vec<DockItem> {
    leave_out_gone(elsewhere, cx);
    let (recent, to_write) = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if !st.loaded {
            return items;
        }
        let noted = recents::note(&mut st.list, &items, now_ms());
        let write = writes_now(noted, st.written.map(|t| t.elapsed()));
        if write {
            st.written = Some(Instant::now());
        }
        (recents::idle(&st.list, &items, elsewhere, recents::SHOWN), write.then(|| st.list.clone()))
    };
    if let (Some(list), Some(path)) = (to_write, path()) {
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = recents::save(&path, &list) {
                    log::warn!("dock: the recent apps could not be written: {e}");
                }
            })
            .detach();
    }
    recents::place(items, recent)
}

/// Takes the apps that were uninstalled since they were noted off the islands (issue 9315). The disk is asked on a worker, at most
/// once in [`LOOK_EVERY`], and only when an island refreshes: nothing wakes for it. One that still runs is left for later: it would
/// be noted again at once.
fn leave_out_gone(running: &[String], cx: &gpui::App) {
    let list = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if st.list.is_empty() || st.looked.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
            return;
        }
        st.looked = Some(Instant::now());
        st.list.iter().filter(|r| !running.contains(&r.key)).cloned().collect::<Vec<_>>()
    };
    cx.spawn(async move |cx| {
        let gone = cx.background_executor().spawn(async move { recents::gone(&list) }).await;
        if !gone.is_empty() {
            cx.update(|cx| {
                for key in &gone {
                    remove(key, cx);
                }
            });
        }
    })
    .detach();
}

/// Whether `key` is currently in the remembered recent apps list.
pub fn contains(key: &str) -> bool {
    let st = STATE.lock().unwrap_or_else(|p| p.into_inner());
    st.loaded && st.list.iter().any(|r| r.key == key)
}

/// Removes `key` from the remembered recent apps list and writes the updated file in the background (issue 6561).
pub fn remove(key: &str, cx: &mut gpui::App) {
    let to_write = {
        let mut st = STATE.lock().unwrap_or_else(|p| p.into_inner());
        let before = st.list.len();
        st.list.retain(|r| r.key != key);
        if st.list.len() == before {
            return;
        }
        st.written = Some(Instant::now());
        st.list.clone()
    };
    if let Some(path) = path() {
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = recents::save(&path, &to_write) {
                    log::warn!("dock: the recent apps could not be written: {e}");
                }
            })
            .detach();
    }
    super::own_pins::reload_islands(cx);
}

#[cfg(test)]
mod tests {
    use super::{ORDER_WRITE_EVERY, writes_now};
    use rf_win::dock::recents::Noted;
    use std::time::Duration;

    #[test]
    fn a_new_app_is_written_at_once_and_a_new_order_only_now_and_then() {
        assert!(!writes_now(Noted::Nothing, None));
        assert!(writes_now(Noted::Apps, Some(Duration::from_secs(1))));
        assert!(writes_now(Noted::Order, None), "nothing was written yet");
        assert!(!writes_now(Noted::Order, Some(Duration::from_secs(5))));
        assert!(writes_now(Noted::Order, Some(ORDER_WRITE_EVERY)));
    }
}
