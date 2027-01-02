//! Packed by scripts/emoji_data.py. IDs are positions in Unicode order and only valid for this list.
//! Keep the exact sequence for drawing, pasting and saving a choice across versions.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use flate2::{Crc, Decompress, FlushDecompress, Status};
use gpui::{App, Task};
use parking_lot::Mutex;

static FILES: &[(&str, &[u8])] = include!("../../assets/emoji/files.rs");

pub(crate) struct Emoji {
    pub sequence: Box<str>,
    pub group: u8,
    pub subgroup: u8,
    /// Emoji version in tenths, independent of the version of the whole list.
    pub(super) version: u8,
    pub(super) supported: bool,
    /// The unmodified row, including for pairs whose base has a different spelling.
    pub family: usize,
}

struct Shared {
    identity: String,
    entries: Vec<Emoji>,
    tones: HashMap<(usize, u8), usize>,
    english: Vec<Box<str>>,
}

pub(crate) struct Index {
    pub code: &'static str,
    shared: &'static Shared,
    local: Option<Vec<Box<str>>>,
    pub(super) search: OnceLock<super::search::Search>,
}

/// One row per language. Keep multi-word keywords together without allocating a string for each.
pub(crate) struct Words<'a> {
    pub name: &'a str,
    keywords: &'a str,
}

impl<'a> Words<'a> {
    fn parse(row: &'a str) -> Self {
        let (name, keywords) = row.split_once('\t').unwrap_or((row, ""));
        Self { name, keywords }
    }

    pub fn keywords(&self) -> impl Iterator<Item = &'a str> {
        self.keywords.split_terminator('\t')
    }
}

impl Index {
    pub fn entries(&self) -> &'static [Emoji] {
        &self.shared.entries
    }

    /// Only base choices follow the preference. An explicit search hit keeps its spelling.
    pub fn toned(&self, id: usize, tone: u8) -> usize {
        if tone == 0 { return id; }
        self.shared.tones.get(&(id, tone)).copied().filter(|&i| self.entries()[i].supported).unwrap_or(id)
    }

    /// The display name is always in the first result. Search both sets of words.
    pub fn words(&self, id: usize) -> Option<(Words<'_>, Words<'_>)> {
        let english = Words::parse(self.shared.english.get(id)?);
        let mut local = Words::parse(self.local.as_ref().map_or("", |rows| rows[id].as_ref()));
        if local.name.is_empty() {
            local.name = english.name;
        }
        Some((local, english))
    }
}

/// A language change can overtake a load. Check again on the interface thread before handing it back.
/// None means even the list or English failed, so the caller can leave Emoji to Windows.
pub(crate) fn load(cx: &mut App) -> Task<Option<Arc<Index>>> {
    cx.spawn(async move |cx| {
        loop {
            let code = rf_i18n::active().code();
            let result = cx.background_executor().spawn(async move { cached(code) }).await;
            if code == rf_i18n::active().code() {
                return result;
            }
        }
    })
}

fn packed(code: &str) -> Option<&'static [u8]> {
    FILES.iter().find(|(tag, _)| *tag == code).map(|(_, bytes)| *bytes)
}

// Only workers ever take the lock. Two openings can share a single inflation.
pub(super) fn cached(code: &'static str) -> Option<Arc<Index>> {
    static SHARED: OnceLock<Option<Shared>> = OnceLock::new();
    // (the last two languages: switching away and back does not rebuild 3,963 rows)
    static CURRENT: Mutex<Vec<Arc<Index>>> = Mutex::new(Vec::new());
    let shared = SHARED.get_or_init(|| {
        let mut shared = Shared::read(packed("list")?, packed("en")?)?;
        super::coverage::detect(&mut shared.entries);
        Some(shared)
    }).as_ref()?;
    let mut current = CURRENT.lock();
    if let Some(at) = current.iter().position(|index| index.code == code) {
        let index = current.remove(at);
        current.push(index.clone());
        return Some(index);
    }
    let index = Arc::new(shared.translated(code, packed(code)));
    current.push(index.clone());
    if current.len() > 2 {
        current.remove(0);
    }
    Some(index)
}

// The largest language is under 900 KiB. Require the zlib trailer even when the last row looks complete.
const LIMIT: usize = 2 * 1024 * 1024;

fn inflate(bytes: &[u8]) -> Option<String> {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::with_capacity(LIMIT);
    let status = decoder.decompress_vec(bytes, &mut out, FlushDecompress::Finish).ok()?;
    if status != Status::StreamEnd || decoder.total_in() != bytes.len() as u64 || out.len() > LIMIT {
        return None;
    }
    String::from_utf8(out).ok()
}

fn unpack<'a>(text: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let (header, body) = text.split_once('\n')?;
    let mut fields = header.splitn(3, '\t');
    if fields.next()? != "emoji1" || fields.next()? != tag || !body.ends_with('\n') || body.contains('\r') {
        return None;
    }
    Some((fields.next()?, body))
}

fn language(bytes: &[u8], tag: &str, identity: &str, count: usize) -> Option<Vec<Box<str>>> {
    let text = inflate(bytes)?;
    let (id, body) = unpack(&text, tag)?;
    if id != identity || body.lines().count() != count {
        return None;
    }
    let mut rows = Vec::with_capacity(count);
    for row in body.lines() {
        let mut fields = row.split('\t');
        if (fields.next()?.is_empty() && tag == "en") || fields.any(str::is_empty) {
            return None;
        }
        rows.push(row.into());
    }
    Some(rows)
}

impl Shared {
    fn read(list: &[u8], en: &[u8]) -> Option<Self> {
        let text = inflate(list)?;
        let (identity, body) = unpack(&text, "list")?;
        let mut fields = identity.split('\t');
        let version = fields.next()?;
        let count: usize = fields.next()?.parse().ok()?;
        let mut crc = Crc::new();
        crc.update(body.as_bytes());
        if version.is_empty() || count == 0 || body.lines().count() != count
            || fields.next()? != format!("{:08x}", crc.sum()) || fields.next().is_some() {
            return None;
        }
        let mut entries: Vec<Emoji> = Vec::with_capacity(count);
        for (id, line) in body.lines().enumerate() {
            let mut fields = line.split('\t');
            let sequence = fields.next()?;
            let group = fields.next()?.parse().ok()?;
            let subgroup = fields.next()?.parse().ok()?;
            let version = fields.next()?.parse().ok()?;
            let family = match fields.next() {
                Some(link) => {
                    let base: usize = link.parse().ok()?;
                    let row = entries.get(base)?;
                    if row.family != base || row.group != group {
                        return None;
                    }
                    base
                }
                None => id,
            };
            if sequence.is_empty() || group >= 9 || version == 0 || fields.next().is_some()
                || entries.last().is_some_and(|prev| (prev.group, prev.subgroup) > (group, subgroup)) {
                return None;
            }
            entries.push(Emoji { sequence: sequence.into(), group, subgroup, version, supported: true, family });
        }
        let english = language(en, "en", identity, count)?;
        let mut tones = HashMap::new();
        for (id, entry) in entries.iter().enumerate() {
            // Family links already account for selector changes and the two-hand
            // spelling of a handshake. Mixed pairs are exact choices only.
            let mut modifiers = entry.sequence.chars().filter(|c| ('🏻'..='🏿').contains(c));
            if let Some(first) = modifiers.next() && modifiers.all(|c| c == first) {
                let tone = (first as u32 - '🏻' as u32 + 1) as u8;
                tones.insert((entry.family, tone), id);
            }
        }
        Some(Self { identity: identity.into(), entries, tones, english })
    }

    fn translated(&'static self, code: &'static str, bytes: Option<&[u8]>) -> Index {
        let local = bytes.filter(|_| code != "en")
            .and_then(|data| language(data, code, &self.identity, self.entries.len()));
        Index { code, shared: self, local, search: OnceLock::new() }
    }
}

#[cfg(test)]
pub(super) fn emoji_13() -> Index {
    static DATA: OnceLock<Shared> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut shared = Shared::read(packed("list").unwrap(), packed("en").unwrap()).unwrap();
        let mapped = shared.entries.iter().filter(|e| e.version <= 130).flat_map(|e| e.sequence.chars()).collect();
        super::coverage::filter(&mut shared.entries, &mapped);
        shared
    }).translated("en", None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn id(index: &Index, sequence: &str) -> usize {
        index.entries().iter().position(|row| row.sequence.as_ref() == sequence).unwrap()
    }

    #[test]
    fn every_interface_language_matches_the_same_list() {
        let languages = rf_i18n::Lang::all();
        assert_eq!(FILES.len(), languages.len() + 1);
        for lang in languages {
            let tag = lang.code();
            let index = cached(tag).unwrap();
            assert_eq!(index.local.is_some(), tag != "en", "{tag}");
            for i in 0..index.entries().len() {
                let (display, english) = index.words(i).unwrap();
                assert!(!display.name.is_empty() && !english.name.is_empty(), "{tag} row {i}");
            }
            assert!(index.words(index.entries().len()).is_none());
        }
    }

    #[test]
    fn keeps_exact_sequences_and_links_variants_to_their_base() {
        let index = cached("en").unwrap();
        let rows = index.entries();
        assert_eq!(rows.len(), 3963);
        assert_eq!(rows.iter().enumerate().filter(|(i, row)| *i == row.family).count(), 1923);
        assert_eq!(rows[id(&index, "🇹🇷")].group, 8);
        assert_eq!(rows[id(&index, "❤️")].version, 6);
        assert_eq!(rows[id(&index, "😵‍💫")].version, 131);
        assert_eq!(rows[id(&index, "🫠")].version, 140);
        for (variant, base) in [("🫱🏿‍🫲🏼", "🤝"), ("👩🏽‍💻", "👩‍💻"), ("👩🏻‍🤝‍👨🏿", "👫"), ("✌🏽", "✌️")] {
            assert_eq!(rows[id(&index, variant)].family, id(&index, base));
        }
    }

    #[test]
    fn preference_uses_only_listed_variants_with_one_uniform_tone() {
        // The list includes choices newer than the font on the test machine.
        static DATA: OnceLock<Shared> = OnceLock::new();
        let index = DATA.get_or_init(|| Shared::read(packed("list").unwrap(), packed("en").unwrap()).unwrap())
            .translated("en", None);
        for (source, result) in [
            ("👋", "👋🏿"), ("✌️", "✌🏿"), ("👩‍💻", "👩🏿‍💻"), ("🤝", "🤝🏿"),
            ("🧑‍🤝‍🧑", "🧑🏿‍🤝‍🧑🏿"), ("🇹🇷", "🇹🇷"), ("👨‍👩‍👧", "👨‍👩‍👧"),
            ("🫱🏿‍🫲🏼", "🫱🏿‍🫲🏼"), ("👋🏻", "👋🏻"),
        ] {
            let base = id(&index, source);
            assert_eq!(index.toned(base, 0), base);
            assert_eq!(index.toned(base, 5), id(&index, result));
        }
    }

    #[test]
    fn a_saved_tone_cannot_restore_an_unsupported_variant() {
        let index = emoji_13();
        let handshake = id(&index, "🤝");
        assert_eq!(index.toned(handshake, 5), handshake);
        assert_eq!(index.toned(id(&index, "👋"), 5), id(&index, "👋🏿"));
    }

    #[test]
    fn selector_derived_and_parent_annotations_are_bilingual() {
        let tr = cached("tr").unwrap();
        let heart = id(&tr, "❤️");
        let (local, english) = tr.words(heart).unwrap();
        assert_eq!(local.name, "kırmızı kalp");
        assert!(local.keywords().any(|k| k == "kalp"));
        assert_eq!(english.name, "red heart");
        assert!(english.keywords().any(|k| k == "heart"));
        let wave = id(&tr, "👋🏻");
        assert_eq!(tr.words(wave).unwrap().0.name, "el sallama: açık cilt tonu");
        assert_eq!(cached("sr-Cyrl").unwrap().words(heart).unwrap().0.name, "црвено срце");
        let gb = cached("en-GB").unwrap();
        assert_eq!(gb.words(wave).unwrap().0.name, "waving hand: light skin tone");
        assert_eq!(gb.words(id(&gb, "🍬")).unwrap().0.name, "sweet");
    }

    fn compress(data: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn rejects_bad_streams_and_misaligned_rows() {
        let bytes = packed("tr").unwrap();
        assert!(inflate(&bytes[..bytes.len() - 1]).is_none());
        assert!(inflate(&compress(&[0xff])).is_none());
        assert!(inflate(&compress(&vec![b'x'; LIMIT + 1])).is_none());
        let rows = compress(b"emoji1\ttr\tid\n\n\tkalp\n");
        assert!(language(&rows, "tr", "id", 2).is_some());
        assert!(language(&rows, "tr", "old", 2).is_none());
        assert!(language(&rows, "tr", "id", 1).is_none());
        assert!(language(&rows, "de-DE", "id", 2).is_none());
        assert!(language(&compress(b"emoji1\ten\tid\n\n"), "en", "id", 1).is_none());
    }

    #[test]
    fn only_shared_data_failure_disables_emoji() {
        let shared = cached("en").unwrap().shared;
        let fallback = shared.translated("tr", Some(b"broken"));
        assert_eq!(fallback.words(id(&fallback, "❤️")).unwrap().0.name, "red heart");
        assert!(Shared::read(b"broken", packed("en").unwrap()).is_none());
        assert!(Shared::read(packed("list").unwrap(), packed("tr").unwrap()).is_none());
        for row in ["a\t9\t0\t10\n", "a\t0\t0\t10\t7\n", "a\t0\t0\n", "a\t0\t0\t0\n", "a\t0\t0\t256\n"] {
            let mut crc = Crc::new();
            crc.update(row.as_bytes());
            let identity = format!("18.0\t1\t{:08x}", crc.sum());
            let list = compress(format!("emoji1\tlist\t{identity}\n{row}").as_bytes());
            let en = compress(format!("emoji1\ten\t{identity}\nname\n").as_bytes());
            assert!(Shared::read(&list, &en).is_none());
        }
    }
}
