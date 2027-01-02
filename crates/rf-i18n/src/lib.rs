//! UI language. The Turkish source string is the key; English comes from `i18n_en::EN`, the other
//! languages from `locales/<code>.json` (embedded at build time, see build.rs).
//!
//! `t!("Yeni klasör")` returns the string for the active language. Everything is looked up at
//! render time (nothing is cached at startup), so switching the language only needs a window
//! refresh. Strings produced on worker threads (e.g. date-group labels in a finished listing)
//! are translated again where they are drawn, via [`td`].
//!
//! A locale file maps ids to text: the id of a key is its FNV-1a 32 hash in hex
//! (`locales/_source.json` lists every key with its id; `scripts/i18n_check.py` checks files).
//! A missing text falls back to English, then to the Turkish source.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{LazyLock, OnceLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

include!(concat!(env!("OUT_DIR"), "/locales.rs"));

/// The English table. The file stays in rf-app's source folder, where contributors add a pair next to each new text (AGENTS.md).
#[path = "../../rf-app/src/i18n_en.rs"]
pub mod i18n_en;

/// The language setting. `Other(i)` is `LOCALES[i]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Lang {
    /// Follow the Windows UI language.
    #[default]
    System,
    Tr,
    En,
    Other(u16),
}

impl Lang {
    /// "system", "tr", "en" (kept as they were stored before), or a locale code ("de-DE").
    pub fn code(self) -> &'static str {
        match self {
            Lang::System => "system",
            Lang::Tr => "tr",
            Lang::En => "en",
            Lang::Other(i) => LOCALE_CODES.get(i as usize).copied().unwrap_or("en"),
        }
    }

    pub fn from_code(code: &str) -> Lang {
        match code {
            "system" => Lang::System,
            "tr" | "tr-TR" => Lang::Tr,
            "en" | "en-US" => Lang::En,
            c => LOCALE_CODES.iter().position(|code| code.eq_ignore_ascii_case(c)).map_or(Lang::System, |i| Lang::Other(i as u16)),
        }
    }

    /// `System` resolved to a concrete language.
    pub fn resolve(self) -> Lang {
        match self {
            Lang::System => system_lang(),
            other => other,
        }
    }

    /// The language's own name for itself ("Deutsch", "日本語").
    pub fn native_name(self) -> &'static str {
        match self {
            Lang::System => "",
            Lang::Tr => "Türkçe",
            Lang::En => "English",
            Lang::Other(_) => {
                let code = self.code();
                NATIVE.iter().find(|n| n.0 == code).map_or(code, |n| n.1)
            }
        }
    }

    /// Every language offered: Turkish, English, then the locale files, by name. Right-to-left
    /// languages are included as opt-in choices now that GPUI draws RTL glyph runs right to left
    /// (issue 2481, discussion 4246); the layout itself is still left to right.
    pub fn all() -> Vec<Lang> {
        // The list never changes during a run, but the language page asks for it on every
        // render, and sorting it lowercases every native name again each time.
        static ALL: OnceLock<Vec<Lang>> = OnceLock::new();
        ALL.get_or_init(|| {
            let mut v = vec![Lang::Tr, Lang::En];
            let mut others: Vec<Lang> = (0..LOCALE_CODES.len() as u16).map(Lang::Other).collect();
            others.sort_by_key(|l| l.native_name().to_lowercase());
            v.extend(others);
            v
        })
        .clone()
    }
}

impl Lang {
    pub fn is_rtl(self) -> bool {
        RTL.contains(&self.code())
    }
}

/// Written right to left; offered as opt-in in Settings while the layout is still left to right (issue 2481, discussion 4246).
const RTL: &[&str] = &["ar", "he-IL", "fa-IR"];

impl Serialize for Lang {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.code())
    }
}

impl<'de> Deserialize<'de> for Lang {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Lang::from_code(&String::deserialize(d)?))
    }
}

/// Names in their own language, for every locale Files ships (shown when a file exists).
const NATIVE: &[(&str, &str)] = &[
    ("af", "Afrikaans"),
    ("ar", "العربية"),
    ("be-BY", "Беларуская"),
    ("bg", "Български"),
    ("ca", "Català"),
    ("cs-CZ", "Čeština"),
    ("da", "Dansk"),
    ("de-DE", "Deutsch"),
    ("el", "Ελληνικά"),
    ("en-GB", "English (United Kingdom)"),
    ("es-419", "Español (Latinoamérica)"),
    ("es-ES", "Español (España)"),
    ("fa-IR", "فارسی"),
    ("fi-FI", "Suomi"),
    ("fil-PH", "Filipino"),
    ("fr-FR", "Français"),
    ("he-IL", "עברית"),
    ("hi-IN", "हिन्दी"),
    ("hr-HR", "Hrvatski"),
    ("hu-HU", "Magyar"),
    ("hy-AM", "Հայերեն"),
    ("id-ID", "Bahasa Indonesia"),
    ("it-IT", "Italiano"),
    ("ja-JP", "日本語"),
    ("ka", "ქართული"),
    ("km-KH", "ខ្មែរ"),
    ("ko-KR", "한국어"),
    ("lt-LT", "Lietuvių"),
    ("lv-LV", "Latviešu"),
    ("ms-MY", "Bahasa Melayu"),
    ("nb-NO", "Norsk bokmål"),
    ("nl-NL", "Nederlands"),
    ("pl-PL", "Polski"),
    ("pt-BR", "Português (Brasil)"),
    ("pt-PT", "Português (Portugal)"),
    ("ro-RO", "Română"),
    ("ru-RU", "Русский"),
    ("sk-SK", "Slovenčina"),
    ("sq-AL", "Shqip"),
    ("sr-Cyrl", "Српски"),
    ("sv-SE", "Svenska"),
    ("ta", "தமிழ்"),
    ("th-TH", "ไทย"),
    ("uk-UA", "Українська"),
    ("vi", "Tiếng Việt"),
    ("zh-Hans", "简体中文"),
    ("zh-Hant", "繁體中文"),
];

/// Picks the translation for a Windows language tag ("de-AT", "zh-TW", "sr-Cyrl-RS").
fn match_tag(tag: &str) -> Lang {
    let tag = tag.trim();
    let lower = tag.to_ascii_lowercase();
    let lang = lower.split('-').next().unwrap_or("");
    match lang {
        "tr" => return Lang::Tr,
        "en" if lower != "en-gb" => return Lang::En,
        // right to left: keep System on English until the layout is mirrored; users can pick them in Settings (issue 2481, discussion 4246)
        "ar" | "he" | "iw" | "fa" => return Lang::En,
        _ => {}
    }
    let pick = |code: &str| LOCALE_CODES.iter().position(|c| c.eq_ignore_ascii_case(code)).map(|i| Lang::Other(i as u16));
    // exact tag first ("pt-BR", "en-GB", "es-ES")
    if let Some(l) = pick(tag) {
        return l;
    }
    let special = match lang {
        "zh" => Some(if ["-tw", "-hk", "-mo", "-hant"].iter().any(|s| lower.contains(s)) { "zh-Hant" } else { "zh-Hans" }),
        "sr" => Some("sr-Cyrl"),
        "no" | "nb" | "nn" => Some("nb-NO"),
        "es" => Some(if lower == "es-es" { "es-ES" } else { "es-419" }),
        "pt" => Some(if lower == "pt-br" { "pt-BR" } else { "pt-PT" }),
        "en" => Some("en-GB"),
        _ => None,
    };
    if let Some(l) = special.and_then(pick) {
        return l;
    }
    // same language, any region ("de-AT" → "de-DE")
    LOCALE_CODES
        .iter()
        .position(|c| c.split('-').next().is_some_and(|x| x.eq_ignore_ascii_case(lang)))
        .map_or(Lang::En, |i| Lang::Other(i as u16))
}

/// The Windows UI language's best translation (English when there is none).
#[cfg(windows)]
fn system_lang() -> Lang {
    use windows::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
    let mut buf = [0u16; 85];
    let n = unsafe { LCIDToLocaleName(GetUserDefaultUILanguage() as u32, Some(&mut buf), 0) };
    if n <= 1 {
        return Lang::En;
    }
    match_tag(&String::from_utf16_lossy(&buf[..n as usize - 1]))
}

#[cfg(not(windows))]
fn system_lang() -> Lang {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let tag = val.split('.').next().unwrap_or("").split('@').next().unwrap_or("").replace('_', "-");
            if !tag.is_empty() && !tag.eq_ignore_ascii_case("C") && !tag.eq_ignore_ascii_case("POSIX") {
                return match_tag(&tag);
            }
        }
    }
    Lang::En
}

// 0 = Tr, 1 = En, 2 + i = LOCALES[i] (resolved; never System).
static ACTIVE: AtomicU16 = AtomicU16::new(0);

// IN A TEST BUILD the language a test sets is its own thread's (every test runs on a thread of its own): one test goes through all
// the languages and loads every locale file, which takes long enough that tests comparing Turkish texts on other threads failed
// now and then in a full run (two different ones in two runs on 2026-11-14, each fine alone). A thread that set nothing reads
// the process's value, which no test changes any more, so it stays Turkish. (The number-format words in rf-core are still one
// value for the process.)
#[cfg(any(test, feature = "test-threads"))]
thread_local! {
    static TEST_ACTIVE: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
}

/// Sets the UI language (resolving `System`) and the number-format words in rf-core.
pub fn set(lang: Lang) {
    // the shared crates' own texts (errors of file operations and archives) go through the same translations (issue 1225)
    // (rf-app's own `i18n::set` hands the same function to rf-win and rf-archive, which this crate does not depend on)
    rf_core::tr::set_translator(t);
    let l = lang.resolve();
    let code = match l {
        Lang::Tr | Lang::System => 0,
        Lang::En => 1,
        Lang::Other(i) => 2 + i,
    };
    #[cfg(any(test, feature = "test-threads"))]
    TEST_ACTIVE.set(Some(code));
    #[cfg(not(any(test, feature = "test-threads")))]
    ACTIVE.store(code, Ordering::Relaxed);
    rf_core::format::set_english(l != Lang::Tr);
    rf_core::format::set_relative_words(relative_words);
    // (the size names of the language, where it has its own: issue 283, "МБ instead of MB" in Russian)
    rf_core::format::set_units(match l {
        Lang::Other(_) => rf_core::format::units_for(l.code()),
        _ => None,
    });
}

/// The words of the relative times ("5 minutes ago") in the active language, for `rf-core` (which has no table of its own).
///
/// "Just now" is the Start panel's own text. The three counted ones are templates ("{n} min ago", "vor {n} Min.", "3 分钟前"),
/// because the place of the number differs: Turkish puts it first ("5 dakika önce"), German and Chinese do not. A language
/// that has not translated them falls back to English, as every other missing text does. A locale file has one template for
/// each unit, so the forms Arabic needs for the small numbers come from [`arabic_ago`], and the other languages' "1 day ago" from
/// [`rf_core::format::few_days_ago`].
fn relative_words(kind: rf_core::format::Relative, n: i64) -> &'static str {
    use rf_core::format::Relative;
    if active().code() == "ar"
        && let Some(words) = arabic_ago(kind, n)
    {
        return words;
    }
    if kind == Relative::Day
        && let Some(words) = rf_core::format::few_days_ago(active().code(), n)
    {
        return words;
    }
    match kind {
        Relative::Now => t("Az önce"),
        Relative::Minute => ago_template("@ago_minute", "{n} dakika önce", "{n} min ago"),
        Relative::Hour => ago_template("@ago_hour", "{n} saat önce", "{n} h ago"),
        Relative::Day => ago_template("@ago_day", "{n} gün önce", "{n} d ago"),
    }
}

/// Arabic's own forms of a relative time, where the word follows the number: one and two are said by the word alone, 3 to 10
/// (and 103 to 110, ...) take the plural. `None`: the locale file's template, which is right for every other number.
fn arabic_ago(kind: rf_core::format::Relative, n: i64) -> Option<&'static str> {
    use rf_core::format::Relative;
    let (one, two, few) = match kind {
        Relative::Now => return None,
        Relative::Minute => ("منذ دقيقة", "منذ دقيقتين", "منذ {n} دقائق"),
        Relative::Hour => ("منذ ساعة", "منذ ساعتين", "منذ {n} ساعات"),
        Relative::Day => ("منذ يوم", "منذ يومين", "منذ {n} أيام"),
    };
    match n {
        1 => Some(one),
        2 => Some(two),
        _ if (3..=10).contains(&(n % 100)) => Some(few),
        _ => None,
    }
}

/// A relative time's template: the language's own ("@ago_minute"), else Turkish or English.
fn ago_template(key: &str, tr: &'static str, en: &'static str) -> &'static str {
    if is_tr() {
        return tr;
    }
    template(key).unwrap_or(en)
}

/// The active (resolved) language.
pub fn active() -> Lang {
    #[cfg(any(test, feature = "test-threads"))]
    let code = TEST_ACTIVE.get().unwrap_or_else(|| ACTIVE.load(Ordering::Relaxed));
    #[cfg(not(any(test, feature = "test-threads")))]
    let code = ACTIVE.load(Ordering::Relaxed);
    match code {
        0 => Lang::Tr,
        1 => Lang::En,
        n => Lang::Other(n - 2),
    }
}

pub fn is_tr() -> bool {
    active() == Lang::Tr
}

/// A small multiply-xor hasher for the English table. Its keys are the program's own static
/// texts, looked up for every label of every frame, so the default hasher's resistance to
/// crafted keys buys nothing here and its cost is paid on every lookup.
#[derive(Default)]
struct FastHasher {
    hash: u64,
}

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            self.add(u64::from_le_bytes(bytes[..8].try_into().unwrap()));
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            self.add(u32::from_le_bytes(bytes[..4].try_into().unwrap()) as u64);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            self.add(b as u64);
        }
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(n as u64);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
}

#[derive(Default)]
struct FastBuildHasher;

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher::default()
    }
}

static EN: LazyLock<HashMap<&'static str, &'static str, FastBuildHasher>> =
    LazyLock::new(|| crate::i18n_en::EN.iter().copied().collect());

/// Compact unpacked locale table: one contiguous text allocation plus a sorted index.
struct LocaleTable {
    text: &'static str,
    entries: Box<[(u32, u32, u16)]>,
}

impl LocaleTable {
    fn empty() -> Self {
        Self { text: "", entries: Box::new([]) }
    }

    fn get(&self, id: u32) -> Option<&'static str> {
        let idx = self.entries.binary_search_by_key(&id, |e| e.0).ok()?;
        let (_, off, len) = self.entries[idx];
        Some(&self.text[off as usize..off as usize + len as usize])
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Unpacked locale tables, each on first use (one text allocation per language instead of thousands).
static TABLES: LazyLock<Vec<OnceLock<LocaleTable>>> = LazyLock::new(|| LOCALE_CODES.iter().map(|_| OnceLock::new()).collect());

fn locale_blob(i: usize) -> Option<&'static [u8]> {
    let start = *LOCALE_OFFSETS.get(i)? as usize;
    let end = *LOCALE_OFFSETS.get(i + 1)? as usize;
    LOCALE_DATA.get(start..end)
}

/// Unpacks one language written by build.rs: its texts in the order of the ids at the front of `LOCALE_DATA`, `\0` between them,
/// `\u{1}` for one it does not have. A corrupt one returns empty (and falls back to English).
fn unpack(code: &str, packed: &[u8]) -> LocaleTable {
    use std::io::Read as _;
    let mut text = String::new();
    if let Err(e) = flate2::read::DeflateDecoder::new(packed).read_to_string(&mut text) {
        log::warn!("i18n: {code} could not be unpacked: {e}");
        return LocaleTable::empty();
    }
    let (ids, _) = LOCALE_DATA[..LOCALE_IDS * 4].as_chunks::<4>();
    let parts: Vec<&str> = text.split('\0').collect();
    if parts.len() != ids.len() {
        log::warn!("i18n: {code} has another number of texts than ids");
        return LocaleTable::empty();
    }
    let mut entries = Vec::with_capacity(ids.len());
    let mut off = 0usize;
    for (id, one) in ids.iter().zip(parts) {
        if one != "\u{1}" {
            let Ok(len) = u16::try_from(one.len()) else {
                log::warn!("i18n: {code} has a text that is too long");
                return LocaleTable::empty();
            };
            entries.push((u32::from_le_bytes(*id), off as u32, len));
        }
        off += one.len() + 1;
    }
    entries.sort_unstable_by_key(|e| e.0);
    LocaleTable { text: Box::leak(text.into_boxed_str()), entries: entries.into_boxed_slice() }
}

fn table(i: u16) -> Option<&'static LocaleTable> {
    let idx = i as usize;
    let cell = TABLES.get(idx)?;
    Some(cell.get_or_init(|| match locale_blob(idx) {
        Some(packed) => unpack(LOCALE_CODES[idx], packed),
        None => LocaleTable::empty(),
    }))
}

/// The English words of a text shown in the active language (a setting's name in Spanish: its English name), for a search that
/// finds things by the names people read in English issues, notes and changelogs (issue 381). `None` for English itself and for a
/// text no table has. A table per language from shown text to English, made once.
pub fn english_of(shown: &str) -> Option<&'static str> {
    // One cell per language (the last is Turkish), so after the first build a lookup
    // takes no lock. Settings search asks this for every title and description it indexes.
    static MAPS: LazyLock<Vec<OnceLock<HashMap<&'static str, &'static str>>>> =
        LazyLock::new(|| (0..=LOCALE_CODES.len()).map(|_| OnceLock::new()).collect());
    let (slot, i) = match active() {
        Lang::En => return None,
        Lang::Tr | Lang::System => (LOCALE_CODES.len(), None),
        Lang::Other(i) if (i as usize) < LOCALE_CODES.len() => (i as usize, Some(i)),
        Lang::Other(_) => return None,
    };
    let map = MAPS[slot].get_or_init(|| {
        let mut m: HashMap<&'static str, &'static str> = HashMap::with_capacity(EN.len());
        for (&tr, &en) in EN.iter() {
            let local = match i {
                None => tr,
                Some(i) => table(i).and_then(|t| t.get(key_id(tr))).unwrap_or(en),
            };
            m.entry(local).or_insert(en);
        }
        m
    });
    map.get(shown).copied().filter(|en| *en != shown)
}

/// The id of a key: FNV-1a 32 over its UTF-8 bytes (same as the tools in scripts/).
pub fn key_id(key: &str) -> u32 {
    key.bytes().fold(0x811C_9DC5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// The id of an English-keyed text ("en:<en>"), hashed from its two parts so `tx` does not
/// build a string on every frame just to hash it. The id is the same as `key_id` of the joined text.
fn en_key_id(en: &str) -> u32 {
    "en:".bytes().chain(en.bytes()).fold(0x811C_9DC5u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193))
}

/// Looks `key` up in the active non-Turkish language (None when missing).
fn lookup(key: &str) -> Option<&'static str> {
    match active() {
        Lang::Tr | Lang::System => None,
        Lang::En => EN.get(key).copied(),
        Lang::Other(i) => table(i).and_then(|t| t.get(key_id(key))).or_else(|| EN.get(key).copied()),
    }
}

/// Translates a Turkish literal. Missing entries fall back to English, then to the Turkish text.
pub fn t(tr: &'static str) -> &'static str {
    if is_tr() {
        return tr;
    }
    match lookup(tr) {
        Some(s) => s,
        None => {
            log::debug!("i18n: missing text for {tr:?}");
            tr
        }
    }
}

/// [`t`] for a tooltip with its key at the end ("Geri al  (Ctrl+Z)"): a language that has no entry for the whole text gets the
/// words translated on their own and the key as it is, instead of the Turkish text (issue 415: Undo and Redo's buttons said
/// "Geri al" in Polish).
pub fn t_tip(tr: &'static str) -> String {
    if is_tr() {
        return tr.to_string();
    }
    if let Some(s) = lookup(tr) {
        return s.to_string();
    }
    match tr.split_once("  (") {
        Some((words, key)) => format!("{}  ({key}", t(words)),
        None => t(tr).to_string(),
    }
}

/// Inline pair for the rare Turkish word that needs two different English translations
/// (e.g. "Açık" = "Light" theme vs "On" toggle). Other languages key it by the English text.
pub fn tx(tr: &'static str, en: &'static str) -> &'static str {
    match active() {
        Lang::Tr | Lang::System => tr,
        Lang::En => en,
        Lang::Other(i) => table(i).and_then(|t| t.get(en_key_id(en))).unwrap_or(en),
    }
}

/// Translates a dynamic string that may be a known Turkish text (error messages from the
/// lower crates, group labels, built-in tag names...). `"Klasör bulunamadı: C:\x"` is handled by
/// translating the part before the first `": "`. Unknown strings are returned unchanged.
/// A text that ends with a code in brackets, "<text> (kod <number>)": the text and the number.
fn coded(s: &str) -> Option<(&str, &str)> {
    let (head, code) = s.strip_suffix(')')?.rsplit_once(" (kod ")?;
    (!head.is_empty() && !code.is_empty() && code.chars().all(|c| c.is_ascii_digit() || c == '-')).then_some((head, code))
}

pub fn td(s: &str) -> String {
    if is_tr() {
        return s.to_string();
    }
    if let Some(t) = lookup(s) {
        return t.to_string();
    }
    // "<text> (kod 87)": a text with a system code after it. The number makes the whole text one nobody listed, so it was shown in
    // Turkish in every language (issue 23, a user of the English interface, with a picture: "Listeleme hatası (kod 87)").
    if let Some((head, code)) = coded(s) {
        return format!("{} ({} {code})", lookup(head).unwrap_or(head), lookup("kod").unwrap_or("code"));
    }
    // "<what>: <why>", each part on its own: an FTP error is "InternetConnect: zaman aşımı", whose first part is a name and whose
    // second is listed (issue 376: the reason stayed Turkish in the English interface)
    if s.contains(": ") {
        let mut any = false;
        let parts: Vec<&str> = s
            .split(": ")
            .map(|p| match lookup(p) {
                Some(t) => {
                    any = true;
                    t
                }
                None => p,
            })
            .collect();
        if any {
            return parts.join(": ");
        }
    }
    s.to_string()
}

/// A counted / templated text of a non-Turkish, non-English language ("@items_one"...).
fn template(key: &str) -> Option<&'static str> {
    match active() {
        Lang::Other(i) => table(i).and_then(|t| t.get(key_id(key))),
        _ => None,
    }
}

/// Percentage in the UI language's order: Turkish "%53", English "53%", French "53 %".
pub fn pct(v: f32) -> String {
    use std::fmt::Write as _;
    match active() {
        Lang::Tr | Lang::System => {
            let mut out = String::with_capacity(8);
            let _ = write!(out, "%{v:.0}");
            out
        }
        _ => {
            let template = template("@percent").unwrap_or("{v}%");
            match template.find("{v}") {
                Some(at) => {
                    let mut out = String::with_capacity(template.len() + 8);
                    out.push_str(&template[..at]);
                    let _ = write!(out, "{v:.0}");
                    out.push_str(&template[at + 3..]);
                    out
                }
                None => template.to_string(),
            }
        }
    }
}

/// A counted text with its number written straight in, instead of formatting the
/// number into its own string and then replacing the marker with it.
fn fill_count(template: &str, n: usize) -> String {
    use std::fmt::Write as _;
    match template.find("{n}") {
        Some(at) => {
            let mut out = String::with_capacity(template.len() + 10);
            out.push_str(&template[..at]);
            let _ = write!(out, "{n}");
            out.push_str(&template[at + 3..]);
            out
        }
        None => template.to_string(),
    }
}

/// Does `n` take the singular text in this language (Unicode CLDR's plural rules)? Not everywhere is that 1 alone: Russian says
/// "21 элемент", and Arabic has its plural after 3 to 10 only ("5 عناصر", but "25 عنصر").
fn takes_singular(code: &str, n: usize) -> bool {
    match code {
        "ar" => !(3..=10).contains(&(n % 100)),
        "ru-RU" | "uk-UA" | "be-BY" | "hr-HR" | "sr-Cyrl" | "lt-LT" | "lv-LV" => n % 10 == 1 && n % 100 != 11,
        "fr-FR" => n < 2,
        _ => n == 1,
    }
}

/// Does `n` take the "few" text in this language (Unicode CLDR's plural rules)? Russian says "2 элемента" and "22 элемента" but
/// "5 элементов" and "12 элементов", Polish "2 elementy" but "5 elementów", Czech "2 položky" but "5 položek". With only a singular
/// and a plural text, Russian showed "22 элементов".
fn takes_few(code: &str, n: usize) -> bool {
    match code {
        "ru-RU" | "uk-UA" | "be-BY" | "hr-HR" | "sr-Cyrl" | "pl-PL" => (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)),
        "lt-LT" => (2..=9).contains(&(n % 10)) && !(11..=19).contains(&(n % 100)),
        "cs-CZ" | "sk-SK" => (2..=4).contains(&n),
        _ => false,
    }
}

/// The template `n` takes among a counted text's `[one, few, other]` keys in the language `code`, looked up with `template`. A
/// language whose locale has no "few" text yet keeps its plural one, as before. Pure.
fn counted_template(code: &str, n: usize, keys: [&str; 3], template: impl Fn(&str) -> Option<&'static str>) -> Option<&'static str> {
    let [one, few, other] = keys;
    if takes_singular(code, n) {
        template(one)
    } else if takes_few(code, n) {
        template(few).or_else(|| template(other))
    } else {
        template(other)
    }
}

fn counted(n: usize, tr: &str, keys: [&str; 3], en_one: &str, en_other: &str) -> String {
    match active() {
        Lang::Tr | Lang::System => fill_count(tr, n),
        lang => {
            let fallback = if n == 1 { en_one } else { en_other };
            fill_count(counted_template(lang.code(), n, keys, template).unwrap_or(fallback), n)
        }
    }
}

/// "1 öğe" / "5 öğe" (Tr), "1 item" / "5 items" (En).
pub fn items(n: usize) -> String {
    counted(n, "{n} öğe", ["@items_one", "@items_few", "@items_other"], "{n} item", "{n} items")
}

/// "3 öğe seçildi" / "3 items selected".
pub fn items_selected(n: usize) -> String {
    counted(n, "{n} öğe seçildi", ["@selected_one", "@selected_few", "@selected_other"], "{n} item selected", "{n} items selected")
}

/// "4 klasör" / "4 folders".
pub fn folders(n: usize) -> String {
    counted(n, "{n} klasör", ["@folders_one", "@folders_few", "@folders_other"], "{n} folder", "{n} folders")
}

/// "24 dosya" / "24 files".
pub fn files(n: usize) -> String {
    counted(n, "{n} dosya", ["@files_one", "@files_few", "@files_other"], "{n} file", "{n} files")
}

#[macro_export]
macro_rules! t {
    ($s:literal) => {
        $crate::t($s)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every locale is stored deflated (build.rs) and comes back with the exact same entries as its JSON file.
    #[test]
    fn every_stored_locale_unpacks_into_its_texts() {
        assert!(LOCALE_CODES.len() > 40, "the locale files are embedded");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rf-app/locales");
        for (i, &code) in LOCALE_CODES.iter().enumerate() {
            let packed = locale_blob(i).unwrap_or_else(|| panic!("{code}: missing blob"));
            assert!(!packed.is_empty(), "{code}");
            let unpacked = table(i as u16).expect("locale table");
            assert!(unpacked.len() > 100, "{code} has its texts");
            let json = std::fs::read_to_string(dir.join(format!("{code}.json"))).unwrap();
            let expected: HashMap<String, String> = serde_json::from_str(&json).unwrap();
            let mut valid = 0usize;
            for (k, v) in &expected {
                if let Ok(id) = u32::from_str_radix(k, 16) {
                    valid += 1;
                    assert_eq!(unpacked.get(id), Some(v.as_str()), "{code} key {k}");
                }
            }
            assert_eq!(unpacked.len(), valid, "{code} entry count");
        }
    }

    #[test]
    fn en_keys_unique_and_nonempty() {
        let mut seen = std::collections::HashSet::new();
        for (tr, en) in crate::i18n_en::EN {
            assert!(seen.insert(*tr), "duplicate key {tr:?}");
            assert!(!en.is_empty(), "empty English for {tr:?}");
        }
        assert_eq!(EN.len(), crate::i18n_en::EN.len());
    }

    #[test]
    fn ids_match_the_tools() {
        // python: fnv1a32("Aranacak metin") in scripts → 29b4f21c
        assert_eq!(format!("{:08x}", key_id("Aranacak metin")), "29b4f21c");
        assert_eq!(en_key_id("Light"), key_id("en:Light"));
    }

    #[test]
    fn codes_round_trip_and_windows_tags_match() {
        assert_eq!(Lang::from_code("tr"), Lang::Tr);
        assert_eq!(Lang::from_code("en"), Lang::En);
        assert_eq!(Lang::from_code("system"), Lang::System);
        assert_eq!(Lang::from_code("xx-YY"), Lang::System);
        assert_eq!(match_tag("tr-TR"), Lang::Tr);
        assert_eq!(match_tag("en-US"), Lang::En);
        let all = Lang::all();
        for &l in &all {
            assert_eq!(Lang::from_code(l.code()), l);
            assert!(!l.native_name().is_empty());
        }
        // issue 2481, discussion 4246: RTL locales are offered in Settings as opt-in, while System stays on English
        for &code in RTL {
            let l = Lang::from_code(code);
            assert!(l.is_rtl(), "{code} should be marked RTL");
            assert!(all.contains(&l), "{code} should be offered in Lang::all()");
        }
        assert_eq!(match_tag("ar-SA"), Lang::En);
        assert_eq!(match_tag("he-IL"), Lang::En);
        assert_eq!(match_tag("fa-IR"), Lang::En);
        if let Some(i) = LOCALE_CODES.iter().position(|&c| c == "de-DE") {
            assert_eq!(match_tag("de-AT"), Lang::Other(i as u16));
        }
        if let Some(i) = LOCALE_CODES.iter().position(|&c| c == "zh-Hant") {
            assert_eq!(match_tag("zh-TW"), Lang::Other(i as u16));
        }
        if let Some(i) = LOCALE_CODES.iter().position(|&c| c == "es-419") {
            assert_eq!(match_tag("es-MX"), Lang::Other(i as u16));
        }
    }

    #[test]
    fn arabic_relative_times_follow_the_number() {
        use rf_core::format::Relative::{Day, Hour, Minute, Now};
        assert_eq!(arabic_ago(Minute, 1), Some("منذ دقيقة"));
        assert_eq!(arabic_ago(Hour, 2), Some("منذ ساعتين"));
        for n in [3, 10, 103, 110] {
            assert_eq!(arabic_ago(Day, n), Some("منذ {n} أيام"), "{n}");
        }
        // the locale file's template
        for n in [0, 11, 59, 99, 100, 101, 102, 111] {
            assert_eq!(arabic_ago(Minute, n), None, "{n}");
        }
        assert_eq!(arabic_ago(Now, 0), None);
    }

    #[test]
    fn turkish_is_identity_and_english_translates() {
        // One test mutates the global language; keep everything in it.
        set(Lang::Tr);
        for (tr, _) in crate::i18n_en::EN {
            assert_eq!(t(tr), *tr);
        }
        assert_eq!(items(1), "1 öğe");
        assert_eq!(pct(53.), "%53");
        set(Lang::En);
        assert_eq!(t("Yeni klasör"), "New folder");
        assert_eq!(t("Pil azaldı"), "Low battery");
        assert_eq!(t("Pilde"), "On battery");
        assert_eq!(items(1), "1 item");
        assert_eq!(items(3), "3 items");
        assert_eq!(items_selected(2), "2 items selected");
        assert_eq!(pct(53.), "53%");
        assert_eq!(td("Klasör bulunamadı: C:/x"), "Folder not found: C:/x");
        // a text with a system code after it is translated around its number
        assert_eq!(td("Listeleme hatası (kod 87)"), "Listing error (code 87)");
        // issue 376: every part of "<step>: <reason>" (FTP's errors), a name that is not listed kept as it is
        assert_eq!(td("FTP bağlantısı: zaman aşımı"), "FTP connection: timed out");
        assert_eq!(td("InternetConnect: zaman aşımı"), "InternetConnect: timed out");
        assert_eq!(td("FTP listeleme: bağlantı kesildi"), "FTP listing: the connection was lost");
        assert_eq!(td("Listeleme hatası (kod -5)"), "Listing error (code -5)");
        assert_eq!(td("bilinmeyen bir metin (kod 3)"), "bilinmeyen bir metin (code 3)", "a text nobody listed keeps its words");
        assert_eq!(td("rapor (kod yok).txt"), "rapor (kod yok).txt", "a file's name that only looks like it is left alone");
        assert_eq!(coded("Listeleme hatası (kod 87)"), Some(("Listeleme hatası", "87")));
        assert_eq!(coded("(kod 87)"), None);
        assert_eq!(coded("Listeleme hatası (kod )"), None);
        assert_eq!(td("kullanıcı dosyası.txt"), "kullanıcı dosyası.txt");
        assert_eq!(rf_core::format::size(1536), "1.50 KB");
        // the relative times of the file list follow the UI language, not just "Turkish or not"
        assert_eq!(relative_words(rf_core::format::Relative::Now, 0), "Just now");
        assert_eq!(
            relative_words(rf_core::format::Relative::Minute, 5),
            "{n} min ago"
        );
        assert_eq!(relative_words(rf_core::format::Relative::Day, 5), "{n} d ago");
        // every locale file: readable, and a missing text falls back to English
        for i in 0..LOCALE_CODES.len() as u16 {
            set(Lang::Other(i));
            assert!(!table(i).unwrap().is_empty(), "{} is empty or unreadable", LOCALE_CODES[i as usize]);
            assert!(!t("Yeni klasör").is_empty());
            assert!(items(5).contains('5'));
            // issue 381: a shown name leads to its English one (the settings search)
            let shown = t("Yeni klasör");
            assert!(shown == "New folder" || english_of(shown) == Some("New folder"), "{}: {shown}", LOCALE_CODES[i as usize]);
            // every locale has the three counted relative times, and the number is in them (asked with one that every language
            // writes: Arabic says 1 and 2 by the word alone)
            for kind in [
                rf_core::format::Relative::Minute,
                rf_core::format::Relative::Hour,
                rf_core::format::Relative::Day,
            ] {
                let words = relative_words(kind, 11);
                assert!(
                    words.contains("{n}"),
                    "{}: {words:?} has no number",
                    LOCALE_CODES[i as usize]
                );
            }
        }
        // the finished text, as the file list shows it; Arabic changes the word with the number, the others keep their template.
        // (a thread for each: rf-core keeps a drawn text for a second without the language in its key)
        let ago = |lang: Lang, kind: rf_core::format::Relative, n: i64| {
            let unit = match kind {
                rf_core::format::Relative::Now => 0,
                rf_core::format::Relative::Minute => 60_000,
                rf_core::format::Relative::Hour => 3_600_000,
                rf_core::format::Relative::Day => 86_400_000,
            };
            let show = move || {
                set(lang);
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
                rf_core::format::datetime(now - n * unit)
            };
            std::thread::spawn(show).join().unwrap()
        };
        use rf_core::format::Relative::{Day, Hour, Minute, Now};
        let mut wrong = Vec::new();
        for (code, kind, n, want) in [
            ("ar", Now, 0, "الآن"),
            ("ar", Minute, 1, "منذ دقيقة"),
            ("ar", Minute, 2, "منذ دقيقتين"),
            ("ar", Minute, 3, "منذ 3 دقائق"),
            ("ar", Minute, 10, "منذ 10 دقائق"),
            ("ar", Minute, 11, "منذ 11 دقيقة"),
            ("ar", Minute, 59, "منذ 59 دقيقة"),
            ("ar", Hour, 1, "منذ ساعة"),
            ("ar", Hour, 2, "منذ ساعتين"),
            ("ar", Hour, 5, "منذ 5 ساعات"),
            ("ar", Hour, 11, "منذ 11 ساعة"),
            ("ar", Hour, 23, "منذ 23 ساعة"),
            ("ar", Day, 1, "منذ يوم"),
            ("ar", Day, 2, "منذ يومين"),
            ("ar", Day, 5, "منذ 5 أيام"),
            ("de-DE", Minute, 1, "vor 1 Min."),
            ("de-DE", Minute, 5, "vor 5 Min."),
            ("de-DE", Hour, 2, "vor 2 Std."),
            ("de-DE", Day, 5, "vor 5 Tagen"),
            ("de-DE", Day, 1, "vor 1 Tag"),
            ("fr-FR", Day, 1, "il y a 1 jour"),
            ("fr-FR", Day, 2, "il y a 2 jours"),
            ("fr-FR", Hour, 1, "il y a 1 h"),
            ("es-ES", Day, 1, "hace 1 día"),
            ("uk-UA", Day, 1, "1 день тому"),
            ("uk-UA", Day, 3, "3 дні тому"),
            ("uk-UA", Day, 5, "5 днів тому"),
            ("ja-JP", Day, 1, "1 日前"),
            ("ru-RU", Minute, 1, "1 мин назад"),
            ("ru-RU", Minute, 5, "5 мин назад"),
            ("ru-RU", Hour, 2, "2 ч назад"),
            ("ru-RU", Day, 5, "5 дн. назад"),
            ("en", Minute, 1, "1 min ago"),
            ("en", Minute, 5, "5 min ago"),
            ("en", Hour, 2, "2 h ago"),
            ("en", Day, 5, "5 d ago"),
            ("tr", Minute, 1, "1 dakika önce"),
            ("tr", Minute, 5, "5 dakika önce"),
            ("tr", Hour, 2, "2 saat önce"),
            ("tr", Day, 5, "5 gün önce"),
        ] {
            let got = ago(Lang::from_code(code), kind, n);
            if got != want {
                wrong.push(format!("{code}: {got:?}, not {want:?}"));
            }
        }
        assert!(wrong.is_empty(), "relative times:\n{}", wrong.join("\n"));
        if let Some(i) = LOCALE_CODES.iter().position(|&c| c == "zh-Hans") {
            set(Lang::Other(i as u16));
            assert_eq!(
                relative_words(rf_core::format::Relative::Minute, 5),
                "{n} 分钟前"
            );
            assert_eq!(
                relative_words(rf_core::format::Relative::Hour, 5),
                "{n} 小时前"
            );
            assert_eq!(relative_words(rf_core::format::Relative::Day, 5), "{n} 天前");
        }
        // "1 day ago" is not the template of the other days in the languages it is written out for, and it has the same shape
        // (a language that gets another template later has to change both)
        for i in 0..LOCALE_CODES.len() as u16 {
            set(Lang::Other(i));
            let code = LOCALE_CODES[i as usize];
            let Some(one) = rf_core::format::few_days_ago(code, 1) else { continue };
            let many = relative_words(rf_core::format::Relative::Day, 9);
            assert_ne!(one, many, "{code}");
            let ends = |s: &'static str| (s.starts_with("{n}"), s.split(' ').count());
            assert_eq!(ends(one), ends(many), "{code}: {one:?} beside {many:?}");
        }
        // the word after a number: not every language has its singular for 1 alone
        for (code, n, shown) in [
            ("ar", 0, "0 عنصر"),
            ("ar", 1, "1 عنصر"),
            ("ar", 3, "3 من العناصر"),
            ("ar", 10, "10 من العناصر"),
            ("ar", 11, "11 عنصر"),
            ("ar", 25, "25 عنصر"),
            ("ar", 100, "100 عنصر"),
            ("ar", 103, "103 من العناصر"),
            ("ru-RU", 5, "5 элементов"),
            ("ru-RU", 11, "11 элементов"),
            ("ru-RU", 21, "21 элемент"),
            ("ru-RU", 111, "111 элементов"),
            ("fr-FR", 0, "0 élément"),
            ("fr-FR", 2, "2 éléments"),
            // one form for 1 alone, as before
            ("de-DE", 21, "21 Elemente"),
            ("pl-PL", 21, "21 elementów"),
        ] {
            set(Lang::from_code(code));
            assert_eq!(items(n), shown, "{code}");
        }
        set(Lang::from_code("ar"));
        assert_eq!(items_selected(25), "تم تحديد 25 عنصر");
        assert_eq!(items_selected(4), "تم تحديد 4 من العناصر");
        // the singular text is shown with other numbers too, so the number has to be in it in every language
        for i in 0..LOCALE_CODES.len() as u16 {
            set(Lang::Other(i));
            for key in ["@items_one", "@selected_one", "@items_few", "@selected_few", "@folders_few", "@files_few"] {
                assert!(template(key).is_none_or(|s| s.contains("{n}")), "{} {key}", LOCALE_CODES[i as usize]);
            }
        }
        set(Lang::Tr);
        assert_eq!(td("Listeleme hatası (kod 87)"), "Listeleme hatası (kod 87)", "Turkish is the text itself");
        assert_eq!(english_of("Yeni klasör"), Some("New folder"));
        assert_eq!(english_of("bambaşka bir metin"), None);
        assert_eq!(rf_core::format::size(1536), "1,50 KB");
        assert_eq!(relative_words(rf_core::format::Relative::Now, 0), "Az önce");
        assert_eq!(
            relative_words(rf_core::format::Relative::Minute, 5),
            "{n} dakika önce"
        );
    }

    /// The "few" form: 2 to 4 and 22 to 24 but not 12 to 14 in Russian and Polish, 2 to 4 alone in Czech, none in German.
    #[test]
    fn two_to_four_take_the_few_form_where_a_language_has_one() {
        for (code, n, few) in [
            ("ru-RU", 2, true),
            ("ru-RU", 4, true),
            ("ru-RU", 5, false),
            ("ru-RU", 12, false),
            ("ru-RU", 14, false),
            ("ru-RU", 22, true),
            ("ru-RU", 104, true),
            ("ru-RU", 111, false),
            ("pl-PL", 23, true),
            ("pl-PL", 13, false),
            ("lt-LT", 9, true),
            ("lt-LT", 15, false),
            ("cs-CZ", 3, true),
            ("cs-CZ", 23, false),
            ("de-DE", 3, false),
            ("fr-FR", 3, false),
        ] {
            assert_eq!(takes_few(code, n), few, "{code} {n}");
        }
    }

    /// A language picks its "few" text when it has one and keeps its plural text when it has none; one and other stay as they were.
    #[test]
    fn a_language_without_its_few_text_keeps_the_plural_one() {
        let keys = ["@items_one", "@items_few", "@items_other"];
        let full = |key: &str| match key {
            "@items_one" => Some("{n} элемент"),
            "@items_few" => Some("{n} элемента"),
            "@items_other" => Some("{n} элементов"),
            _ => None,
        };
        let no_few = |key: &str| if key == "@items_few" { None } else { full(key) };
        assert_eq!(counted_template("ru-RU", 22, keys, full), Some("{n} элемента"));
        assert_eq!(counted_template("ru-RU", 21, keys, full), Some("{n} элемент"));
        assert_eq!(counted_template("ru-RU", 25, keys, full), Some("{n} элементов"));
        assert_eq!(counted_template("ru-RU", 22, keys, no_few), Some("{n} элементов"));
        assert_eq!(counted_template("de-DE", 3, keys, full), Some("{n} элементов"), "German has no few form");
    }
}
