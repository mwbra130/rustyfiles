//! Only exact sequences survive a change of Unicode version. A family has one place
//! in Recent even when its last two uses had different tones.

use std::io::{self, Read};
use std::path::Path;

use serde::{Deserialize, Serialize};
use super::data::Emoji;

const LIMIT: usize = 24;
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    tone: u8,
    recent: Vec<String>,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub(super) struct Preferences {
    pub tone: u8,
    pub recent: Vec<usize>,
}

impl Preferences {
    fn decode(bytes: &[u8], entries: &[Emoji]) -> Self {
        let file: File = serde_json::from_slice(bytes).unwrap_or_default();
        let mut recent = Vec::new();
        let mut families = std::collections::HashSet::new();
        for sequence in file.recent {
            if let Some(id) = entries.iter().position(|e| e.sequence.as_ref() == sequence.as_str())
                && families.insert(entries[id].family) {
                recent.push(id);
                if recent.len() == LIMIT { break; }
            }
        }
        Self { tone: if file.tone <= 5 { file.tone } else { 0 }, recent }
    }

    fn read(path: &Path, entries: &[Emoji]) -> io::Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES { return Ok(Self::default()); }
        Ok(Self::decode(&bytes, entries))
    }

    fn save(&self, path: &Path, entries: &[Emoji]) -> io::Result<()> {
        let recent = self.recent.iter().map(|&id| entries[id].sequence.to_string()).collect();
        let bytes = serde_json::to_vec(&File { tone: self.tone, recent })?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let result = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result
    }

    fn record(&mut self, id: usize, entries: &[Emoji]) {
        self.recent.retain(|&old| entries[old].family != entries[id].family);
        self.recent.insert(0, id);
        self.recent.truncate(LIMIT);
    }
}

#[cfg(windows)]
pub(super) mod worker {
    use futures::{StreamExt, channel::{mpsc, oneshot}};
    use gpui::{App, Global};
    use super::{Emoji, Preferences};

    enum Request {
        Open(&'static [Emoji], oneshot::Sender<Preferences>),
        Pick(usize),
        Tone(u8),
        Clear,
    }

    #[derive(Clone)]
    pub(in crate::emoji_panel) struct History(mpsc::UnboundedSender<Request>);
    impl Global for History {}

    impl History {
        pub fn start(cx: &mut App) -> Self {
            if let Some(history) = cx.try_global::<Self>() {
                return history.clone();
            }
            let (tx, mut rx) = mpsc::unbounded::<Request>();
            // Reads share the queue with writes so an immediate reopen sees the
            // last pick. A read-only portable copy keeps its changes in memory.
            let pool = cx.background_executor().clone();
            cx.background_executor().spawn(async move {
                let path = pool.spawn_blocking(|| crate::settings::local_data_dir().map(|dir| dir.join("emoji.json"))).await;
                let mut prefs = Preferences::default();
                let mut entries: &'static [Emoji] = &[];
                let mut unsaved = false;
                while let Some(request) = rx.next().await {
                    match request {
                        Request::Open(rows, reply) => {
                            entries = rows;
                            if !unsaved && let Some(path) = path.clone() {
                                match pool.spawn_blocking(move || Preferences::read(&path, rows)).await {
                                    Ok(saved) => prefs = saved,
                                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => prefs = Preferences::default(),
                                    Err(_) => {}
                                }
                            }
                            let _ = reply.send(prefs.clone());
                            continue;
                        }
                        Request::Pick(id) if id < entries.len() => prefs.record(id, entries),
                        Request::Pick(_) => continue,
                        Request::Tone(tone) => prefs.tone = tone,
                        Request::Clear => prefs.recent.clear(),
                    }
                    if let Some(path) = path.clone() {
                        let snapshot = prefs.clone();
                        unsaved = pool.spawn_blocking(move || snapshot.save(&path, entries).is_err()).await;
                    }
                }
            }).detach();
            cx.set_global(Self(tx.clone()));
            Self(tx)
        }

        pub async fn open(&self, entries: &'static [Emoji]) -> Preferences {
            let (tx, rx) = oneshot::channel();
            let _ = self.0.unbounded_send(Request::Open(entries, tx));
            rx.await.unwrap_or_default()
        }

        pub fn pick(&self, id: usize) {
            let _ = self.0.unbounded_send(Request::Pick(id));
        }

        pub fn tone(&self, tone: u8) {
            let _ = self.0.unbounded_send(Request::Tone(tone));
        }

        pub fn clear(&self) {
            let _ = self.0.unbounded_send(Request::Clear);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::emoji_panel::data::cached;

    #[test]
    fn recent_keeps_the_latest_exact_spelling_per_family() {
        let rows = cached("en").unwrap().entries();
        let id = |s: &str| rows.iter().position(|e| e.sequence.as_ref() == s).unwrap();
        let mut p = Preferences::default();
        for s in ["👋🏻", "🤝", "👋", "🫱🏿‍🫲🏼"] {
            p.record(id(s), rows);
        }
        assert_eq!(p.recent, [id("🫱🏿‍🫲🏼"), id("👋")]);
        for i in 0..30 { p.record(i, rows); }
        assert_eq!(p.recent, (6..30).rev().collect::<Vec<_>>());
    }

    #[test]
    fn loading_filters_unknown_sequences_duplicates_and_invalid_tones() {
        let rows = cached("en").unwrap().entries();
        for broken in [b"{".as_slice(), b"null", b"[]", b"{}"] {
            assert_eq!(Preferences::decode(broken, rows), Preferences::default());
        }
        let raw = r#"{"tone":9,"recent":["missing","👋🏽","👋","🇹🇷"]}"#;
        let p = Preferences::decode(raw.as_bytes(), rows);
        assert_eq!(p.tone, 0);
        assert_eq!(p.recent.iter().map(|&i| rows[i].sequence.as_ref()).collect::<Vec<_>>(), ["👋🏽", "🇹🇷"]);
    }

    #[test]
    fn replacing_the_file_preserves_tone_when_recent_is_cleared() {
        let rows = cached("en").unwrap().entries();
        let path = std::env::temp_dir().join(format!("rf-emoji-{}.json", std::process::id()));
        let mut p = Preferences { tone: 4, recent: (0..40).collect() };
        p.save(&path, rows).unwrap();
        assert_eq!(Preferences::read(&path, rows).unwrap().recent, (0..LIMIT).collect::<Vec<_>>());
        p.recent.clear();
        p.save(&path, rows).unwrap();
        assert_eq!(Preferences::read(&path, rows).unwrap(), p);
        std::fs::remove_file(path).unwrap();
    }
}
