use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use chrono::{Datelike, Local, TimeZone, Timelike};

static ENGLISH: AtomicBool = AtomicBool::new(false);
static DECIMAL: AtomicBool = AtomicBool::new(false);
static IEC: AtomicBool = AtomicBool::new(false);
static DATE_STYLE: AtomicU8 = AtomicU8::new(0);
/// How the system writes a local date and time (Windows' short date and time, set by the app at start: `set_system_format`).
/// Unset (tests, other platforms): "05.11.2026 13:45".
static SYSTEM_FORMAT: std::sync::OnceLock<fn(&chrono::DateTime<Local>) -> Option<String>> = std::sync::OnceLock::new();
/// The same for the date alone ("17.11.2026"), for the places that show a day and no time: `set_system_date`.
/// Unset (tests, other platforms): "05.11.2026".
static SYSTEM_DATE: std::sync::OnceLock<fn(&chrono::DateTime<Local>) -> Option<String>> = std::sync::OnceLock::new();

/// Gives the date code the system's own way of writing a local date and time (issue 59: "Format of the creation date or last
/// modified date should adhere to the date/time format settings defined by the OS"). Set once.
pub fn set_system_format(f: fn(&chrono::DateTime<Local>) -> Option<String>) {
    let _ = SYSTEM_FORMAT.set(f);
}

/// Gives the date code the system's own way of writing a date with no time. Set once, beside `set_system_format`.
pub fn set_system_date(f: fn(&chrono::DateTime<Local>) -> Option<String>) {
    let _ = SYSTEM_DATE.set(f);
}

/// A local date and time as the system writes it, else "05.11.2026 13:45".
fn local(dt: &chrono::DateTime<Local>) -> String {
    SYSTEM_FORMAT.get().and_then(|f| f(dt)).unwrap_or_else(|| dt.format("%d.%m.%Y %H:%M").to_string())
}

/// A local date as the system writes it, else "05.11.2026".
fn local_date(dt: &chrono::DateTime<Local>) -> String {
    SYSTEM_DATE.get().and_then(|f| f(dt)).unwrap_or_else(|| dt.format("%d.%m.%Y").to_string())
}

/// How dates are shown (Settings → General → Date format).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateStyle {
    /// Recent times as "5 dakika önce", older ones as a short date.
    Relative,
    /// The system's short date and time (Windows' regional format), "05.11.2026 13:45" where there is none.
    Local,
    /// ISO 8601 "2026-11-05 13:45"
    Universal,
}

pub fn set_date_style(s: DateStyle) {
    DATE_STYLE.store(s as u8, Ordering::Relaxed);
}

fn date_style() -> DateStyle {
    match DATE_STYLE.load(Ordering::Relaxed) {
        0 => DateStyle::Relative,
        1 => DateStyle::Local,
        _ => DateStyle::Universal,
    }
}

/// Sizes in powers of 1000 instead of 1024 (Settings → Files & folders → Size format).
pub fn set_decimal_sizes(on: bool) {
    DECIMAL.store(on, Ordering::Relaxed);
}

/// Powers of 1024 written as KiB, MiB, GiB (the IEC names) instead of Explorer's KB, MB, GB. Decimal sizes keep KB, MB, GB, which are
/// right for them.
pub fn set_binary_prefixes(on: bool) {
    IEC.store(on, Ordering::Relaxed);
}

/// UI language switch for the few words in number formats: English uses "bytes" and a decimal
/// point; the default (Turkish) uses "bayt" and a decimal comma.
pub fn set_english(on: bool) {
    ENGLISH.store(on, Ordering::Relaxed);
}

/// A language's own names for sizes, where they are not the Latin "KB", "MB" (Windows writes "1,5 МБ" in Russian): the word for
/// bytes, the five unit names from KB up, the same with the IEC "i", the decimal mark (issue 283) and the mark between the thousands.
/// A language that keeps the Latin names has an entry too when it does not write its numbers the English way.
#[derive(Clone, Debug, PartialEq)]
pub struct Units {
    pub bytes: &'static str,
    pub units: [&'static str; 5],
    pub iec: [&'static str; 5],
    pub mark: char,
    pub group: char,
}

static UNITS: std::sync::RwLock<Option<Units>> = std::sync::RwLock::new(None);

/// The language's own size names, or `None` for the usual ones. Set by the app with the language.
pub fn set_units(u: Option<Units>) {
    if let Ok(mut g) = UNITS.write() {
        *g = u;
    }
}

/// The size names of a language by its code, the Windows app's ("ru-RU") or the Mac's ("ru"), where it has its own: the Cyrillic
/// ones, and Polish "B" with a decimal comma ("1,50 MB", "512 B"; one word for bytes, "bajtów", would be wrong after 2, 3 and 4).
/// Arabic has its own words too, with a decimal point and one word for bytes after every number, as Windows writes them; its IEC
/// names stay Latin. French counts in "octets" ("1,50 Mo", "512 octets"), as Windows does. Persian and Hebrew keep the usual names.
///
/// The other languages with a decimal comma keep KB and MB and get their own marks: "2,40 MB (2.516.582 bytes)" in German, a space
/// between the thousands in Swedish. WHY: without an entry they got the English "2.40 MB (2,516,582 bytes)", where the point and the
/// comma mean the opposite of what the reader is used to. The marks are the CLDR's; French, whose space there is a narrow one, has
/// the usual space that does not break, as not every font has the narrow one. Latin American Spanish writes a point, as English
/// does. Pure.
pub fn units_for(code: &str) -> Option<Units> {
    const LATIN: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    const LATIN_IEC: [&str; 5] = ["KiB", "MiB", "GiB", "TiB", "PiB"];
    const CYR: [&str; 5] = ["КБ", "МБ", "ГБ", "ТБ", "ПБ"];
    const CYR_IEC: [&str; 5] = ["КиБ", "МиБ", "ГиБ", "ТиБ", "ПиБ"];
    const FRENCH: [&str; 5] = ["Ko", "Mo", "Go", "To", "Po"];
    const FRENCH_IEC: [&str; 5] = ["Kio", "Mio", "Gio", "Tio", "Pio"];
    const SPACE: char = '\u{a0}';
    const ARABIC: [&str; 5] = ["كيلوبايت", "ميغابايت", "غيغابايت", "تيرابايت", "بيتابايت"];
    // (exact codes: a Latin-script Serbian, "sr-Latn", must not get the Cyrillic names; the Mac's "sr" is Cyrillic)
    let (bytes, units, iec, mark, group) = match code {
        "ru-RU" | "ru" | "uk-UA" | "uk" | "be-BY" | "be" => ("байт", CYR, CYR_IEC, ',', SPACE),
        "bg" => ("байта", CYR, CYR_IEC, ',', SPACE),
        "sr-Cyrl" | "sr" => ("бајтова", CYR, CYR_IEC, ',', '.'),
        "pl-PL" | "pl" => ("B", LATIN, LATIN_IEC, ',', SPACE),
        "fr-FR" | "fr" => ("octets", FRENCH, FRENCH_IEC, ',', SPACE),
        "ar" => ("بايت", ARABIC, LATIN_IEC, '.', ','),
        "de-DE" | "de" | "es-ES" | "es" | "it-IT" | "it" | "nl-NL" | "nl" | "pt-BR" | "ca" | "da" | "el" | "hr-HR" | "hr" | "id-ID"
        | "id" | "ro-RO" | "ro" | "vi" => ("bytes", LATIN, LATIN_IEC, ',', '.'),
        "pt-PT" | "sv-SE" | "sv" | "nb-NO" | "nb" | "fi-FI" | "fi" | "cs-CZ" | "cs" | "sk-SK" | "sk" | "hu-HU" | "hu" | "lt-LT" | "lt"
        | "lv-LV" | "lv" | "sq-AL" | "sq" | "hy-AM" | "hy" | "ka" | "af" => ("bytes", LATIN, LATIN_IEC, ',', SPACE),
        _ => return None,
    };
    Some(Units { bytes, units, iec, mark, group })
}

/// The words of the relative times ("5 minutes ago"), in the UI language.
///
/// This crate has no translation table of its own (the texts live in `rf-app`), so the app hands the words over instead of a
/// flag: `set_english` alone made every language but Turkish say "3 h ago". The function is asked for a template ("{n} min ago",
/// "vor {n} Min.", "3 分钟前") and puts the number in where `{n}` stands. It is given the number too, because in some languages
/// the word changes with it (Arabic), and a template without `{n}` is shown as it is.
pub type RelativeWords = fn(Relative, i64) -> &'static str;

static RELATIVE_WORDS: std::sync::OnceLock<RelativeWords> = std::sync::OnceLock::new();

/// Gives the relative times their words. Set once (a second call changes nothing).
pub fn set_relative_words(f: RelativeWords) {
    let _ = RELATIVE_WORDS.set(f);
}

/// A span of the relative times: what a "… ago" text counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relative {
    /// "just now"
    Now,
    /// "5 minutes ago"
    Minute,
    /// "3 hours ago"
    Hour,
    /// "2 days ago"
    Day,
}

/// The template of "1 day ago" (and, where the word changes again, of the next few days) in a language whose one template for days, a plural,
/// is wrong with that number: "il y a 1 jours", "vor 1 Tagen". By the language's code, the Windows app's ("fr-FR") or the Mac's ("fr");
/// `None`: the language's own template is right. The words are the CLDR's, the order that of the language's template. The relative
/// times count at most 6 days, and their minutes and hours are abbreviations, which do not change. Pure.
pub fn few_days_ago(code: &str, n: i64) -> Option<&'static str> {
    Some(match (code, n) {
        ("af", 1) => "{n} dag gelede",
        ("be-BY" | "be", 1) => "{n} дзень таму",
        ("be-BY" | "be", 2..=4) => "{n} дні таму",
        ("bg", 1) => "преди {n} ден",
        ("ca", 1) => "fa {n} dia",
        ("cs-CZ" | "cs", 1) => "{n} den zpět",
        ("cs-CZ" | "cs", 2..=4) => "{n} dny zpět",
        ("da", 1) => "{n} dag siden",
        ("de-DE" | "de", 1) => "vor {n} Tag",
        ("el", 1) => "πριν από {n} ημέρα",
        ("es-ES" | "es" | "es-419", 1) => "hace {n} día",
        ("fi-FI" | "fi", 1) => "{n} päivä sitten",
        ("fr-FR" | "fr", 1) => "il y a {n} jour",
        ("hr-HR" | "hr", 1) => "prije {n} dan",
        ("it-IT" | "it", 1) => "{n} giorno fa",
        ("lt-LT" | "lt", 1) => "{n} dieną atgal",
        ("lt-LT" | "lt", 2..=6) => "{n} dienas atgal",
        ("nb-NO" | "nb", 1) => "{n} dag siden",
        ("nl-NL" | "nl", 1) => "{n} dag geleden",
        ("pl-PL" | "pl", 1) => "{n} dzień temu",
        ("pt-BR" | "pt-PT", 1) => "{n} dia atrás",
        ("ro-RO" | "ro", 1) => "{n} zi în urmă",
        ("sk-SK" | "sk", 1) => "pred {n} dňom",
        ("sr-Cyrl" | "sr", 1) => "{n} дан раније",
        ("sv-SE" | "sv", 1) => "{n} dag sedan",
        ("uk-UA" | "uk", 1) => "{n} день тому",
        ("uk-UA" | "uk", 2..=4) => "{n} дні тому",
        _ => return None,
    })
}

/// The words for a language nothing was handed over for: English, or Turkish when `set_english` was not called.
fn english_relative(kind: Relative) -> &'static str {
    match kind {
        Relative::Now => "just now",
        Relative::Minute => "{n} min ago",
        Relative::Hour => "{n} h ago",
        Relative::Day => "{n} d ago",
    }
}

/// Turkish, for the tests and the places that run before the app hands its words over.
fn turkish_relative(kind: Relative) -> &'static str {
    match kind {
        Relative::Now => "az önce",
        Relative::Minute => "{n} dakika önce",
        Relative::Hour => "{n} saat önce",
        Relative::Day => "{n} gün önce",
    }
}

/// A relative time with its number: "5 min ago", "az önce". The words come from [`set_relative_words`]; without it, English or
/// Turkish by `en` (the flag `set_english` sets).
fn relative(kind: Relative, n: i64, en: bool) -> String {
    let template = match RELATIVE_WORDS.get() {
        Some(f) => f(kind, n),
        None if en => english_relative(kind),
        None => turkish_relative(kind),
    };
    template.replace("{n}", &n.to_string())
}

/// A relative time in the UI language's words, for a place that counts the time itself (the Start panel's recent documents): the
/// same text as the file list's, "5 min ago", "vor 5 Min.", "منذ 5 دقائق", so the number and "ago" stand where the language puts them.
pub fn ago(kind: Relative, n: i64) -> String {
    relative(kind, n, ENGLISH.load(Ordering::Relaxed))
}

/// The decimal mark sizes are written with in the interface language, for other numbers that should match them ("4,2 sn" beside
/// "34,5 MB"): the language's own mark when it has one, a point in English, a comma otherwise (Turkish).
pub fn decimal_mark() -> char {
    match UNITS.read().ok().and_then(|g| g.as_ref().map(|u| u.mark)) {
        Some(m) => m,
        None if ENGLISH.load(Ordering::Relaxed) => '.',
        None => ',',
    }
}

/// The mark between the thousands of a whole number, the one [`size_in_step`] uses: the language's own when it has one ("2.516.582" in
/// German, a space that does not break in French), a comma in English, a point otherwise (Turkish).
pub fn group_mark() -> char {
    match UNITS.read().ok().and_then(|g| g.as_ref().map(|u| u.group)) {
        Some(m) => m,
        None if ENGLISH.load(Ordering::Relaxed) => ',',
        None => '.',
    }
}

/// "0 bayt", "512 bayt", "1,2 KB", "34,5 MB", "1,02 GB" (Turkish decimal comma).
pub fn size(bytes: u64) -> String {
    let decimal = DECIMAL.load(Ordering::Relaxed);
    size_with(bytes, ENGLISH.load(Ordering::Relaxed), decimal, !decimal && IEC.load(Ordering::Relaxed))
}

/// [`size`] in one unit whatever the size, so that the sizes of a list compare at a glance (issue 5810). `step`: 0 bytes, 1 KB, 2 MB,
/// 3 GB; `None`: the unit follows the size, as [`size`] has it.
pub fn size_in_step(bytes: u64, step: Option<usize>) -> String {
    let Some(step) = step else { return size(bytes) };
    let decimal = DECIMAL.load(Ordering::Relaxed);
    // formatted under the read guard: the unit table is not cloned out for every size shown
    let guard = UNITS.read().ok();
    let own = guard.as_ref().and_then(|g| g.as_ref());
    fixed_in(bytes, step, ENGLISH.load(Ordering::Relaxed), decimal, !decimal && IEC.load(Ordering::Relaxed), own)
}

/// KB are whole and rounded up, as File Explorer's Size column has them; MB and GB have two decimals, rounded up too, so that a small
/// file does not read as an empty one.
fn fixed_in(bytes: u64, step: usize, en: bool, decimal: bool, iec: bool, own: Option<&Units>) -> String {
    let step = step.min(5);
    let unit = match unit_names(en, iec, own)[step] {
        "bytes" if bytes == 1 => "byte",
        "octets" if bytes < 2 => "octet",
        other => other,
    };
    let mark = own.map_or(if en { '.' } else { ',' }, |o| o.mark);
    let group = own.map_or(if en { ',' } else { '.' }, |o| o.group);
    let parts: u128 = if step < 2 { 1 } else { 100 };
    let base: u128 = if decimal { 1000 } else { 1024 };
    let n = (u128::from(bytes) * parts).div_ceil(base.pow(step as u32));
    let digits = (n / parts).to_string();
    let mut s = String::with_capacity(digits.len() + digits.len() / 3 + 8);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            s.push(group);
        }
        s.push(c);
    }
    if parts > 1 {
        use std::fmt::Write as _;
        let _ = write!(s, "{mark}{:02}", n % parts);
    }
    s.push(' ');
    s.push_str(unit);
    s
}

/// The names of the units, bytes first.
fn unit_names(en: bool, iec: bool, own: Option<&Units>) -> [&'static str; 6] {
    if let Some(o) = own {
        let names = if iec { &o.iec } else { &o.units };
        return [o.bytes, names[0], names[1], names[2], names[3], names[4]];
    }
    let bytes = if en { "bytes" } else { "bayt" };
    if iec { [bytes, "KiB", "MiB", "GiB", "TiB", "PiB"] } else { [bytes, "KB", "MB", "GB", "TB", "PB"] }
}

/// The interface language's name of one unit for a list of round sizes ("100 MB", "100 Mo" in French): 1 KB, 2 MB, 3 GB. The usual
/// name also where the IEC ones are chosen, as these lists have always had it. Pure but for the language.
pub fn unit_name(step: usize) -> &'static str {
    let guard = UNITS.read().ok();
    unit_names(true, false, guard.as_ref().and_then(|g| g.as_ref()))[step.min(5)]
}

fn size_with(bytes: u64, en: bool, decimal: bool, iec: bool) -> String {
    let guard = UNITS.read().ok();
    size_in(bytes, en, decimal, iec, guard.as_ref().and_then(|g| g.as_ref()))
}

fn size_in(bytes: u64, en: bool, decimal: bool, iec: bool, own: Option<&Units>) -> String {
    let base: f64 = if decimal { 1000.0 } else { 1024.0 };
    let units = unit_names(en, iec, own);
    if (bytes as f64) < base {
        // ("1 byte", not "1 bytes")
        // (French has the singular after 0 too: "0 octet")
        let word = match units[0] {
            "bytes" if bytes == 1 => "byte",
            "octets" if bytes < 2 => "octet",
            other => other,
        };
        let mut s = String::with_capacity(24);
        use std::fmt::Write as _;
        let _ = write!(s, "{bytes} {word}");
        return s;
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= base && u < units.len() - 1 {
        v /= base;
        u += 1;
    }
    // The number is rounded for the eye: 1023.999 KB would print as "1024 KB", a unit it is not in
    // (issue 1271). Only a value of 100 or more is printed without decimals, so only it can round up
    // to the base; one step is always enough, as the value just divided is about 1.
    while u < units.len() - 1 && v >= 100.0 && (v + 0.5).floor() >= base {
        v /= base;
        u += 1;
    }
    // The decimals follow the value as printed, not the value before rounding: 99.96 KB is
    // "100 KB", not "100.0 KB", and 9.996 KB is "10.0 KB", not "10.00 KB".
    let v = if v >= 100.0 {
        v
    } else if v >= 10.0 {
        (v * 10.0).round() / 10.0
    } else {
        (v * 100.0).round() / 100.0
    };
    // one string for the whole size: the number is written into it, its point swapped in place, the unit appended
    let mut s = String::with_capacity(24);
    use std::fmt::Write as _;
    let _ = if v >= 100.0 {
        write!(s, "{v:.0}")
    } else if v >= 10.0 {
        write!(s, "{v:.1}")
    } else {
        write!(s, "{v:.2}")
    };
    let mark = match own {
        Some(o) => o.mark,
        None if en => '.',
        None => ',',
    };
    if mark != '.' {
        if let Some(pos) = s.find('.') {
            let mut buf = [0u8; 4];
            s.replace_range(pos..pos + 1, mark.encode_utf8(&mut buf));
        }
    }
    s.push(' ');
    s.push_str(units[u]);
    s
}

#[cfg(test)]
mod units_tests {
    use super::{fixed_in, size_in, units_for};

    /// Issue 5810: one unit for the whole column.
    #[test]
    fn a_size_in_a_fixed_unit_keeps_it_and_is_never_shown_as_nothing() {
        let shown = |bytes: u64, step: usize| fixed_in(bytes, step, true, false, false, None);
        assert_eq!([shown(0, 0), shown(1, 0), shown(1_234_567, 0)], ["0 bytes", "1 byte", "1,234,567 bytes"]);
        assert_eq!([shown(0, 1), shown(1, 1), shown(1024, 1), shown(1025, 1)], ["0 KB", "1 KB", "1 KB", "2 KB"]);
        assert_eq!([shown(1, 2), shown(1536 << 10, 2), shown(5 << 40, 2)], ["0.01 MB", "1.50 MB", "5,242,880.00 MB"]);
        assert_eq!([shown(0, 3), shown(5 << 20, 3), shown(1536 << 20, 3)], ["0.00 GB", "0.01 GB", "1.50 GB"]);
        assert!(shown(u64::MAX, 3).ends_with(" GB"));
        assert_eq!(fixed_in(1_500_000, 1, true, true, false, None), "1,500 KB");
        assert_eq!(fixed_in(1536 << 20, 2, false, false, true, None), "1.536,00 MiB");
        assert_eq!(fixed_in(1536 << 20, 2, true, false, false, units_for("ru-RU").as_ref()), "1\u{a0}536,00 МБ");
    }

    #[test]
    fn a_cyrillic_language_has_its_own_size_names_and_comma() {
        let ru = units_for("ru-RU").unwrap();
        assert_eq!(size_in(1536 * 1024, true, false, false, Some(&ru)), "1,50 МБ");
        assert_eq!(size_in(14, true, false, false, Some(&ru)), "14 байт");
        assert_eq!(size_in(1536, true, false, true, Some(&ru)), "1,50 КиБ");
        assert_eq!(size_in(1536, true, false, false, None), "1.50 KB");
    }

    #[test]
    fn french_counts_in_octets_with_a_decimal_comma() {
        let fr = units_for("fr-FR").unwrap();
        assert_eq!(size_in(1536 * 1024, true, false, false, Some(&fr)), "1,50 Mo");
        assert_eq!(size_in(1536, true, false, true, Some(&fr)), "1,50 Kio");
        assert_eq!([0, 1, 2].map(|n| size_in(n, true, false, false, Some(&fr))), ["0 octet", "1 octet", "2 octets"]);
        assert_eq!(fixed_in(1, 0, true, false, false, Some(&fr)), "1 octet");
        assert_eq!(fixed_in(1536 << 20, 2, true, false, false, Some(&fr)), "1\u{a0}536,00 Mo");
        assert_eq!(units_for("fr"), Some(fr));
    }

    /// Without an entry these fell back to the English marks: "2.40 MB (2,516,582 bytes)".
    #[test]
    fn a_language_with_a_decimal_comma_keeps_kb_and_mb_and_writes_its_own_marks() {
        let shown = |code: &str| {
            let u = units_for(code).unwrap_or_else(|| panic!("{code} has no entry"));
            (size_in(1536 * 1024, true, false, false, Some(&u)), fixed_in(2_516_582, 0, true, false, false, Some(&u)))
        };
        for code in ["de-DE", "de", "es-ES", "es", "it-IT", "nl-NL", "pt-BR", "ca", "da", "el", "hr-HR", "id-ID", "ro-RO", "vi"] {
            assert_eq!(shown(code), ("1,50 MB".into(), "2.516.582 bytes".into()), "{code}");
        }
        for code in ["pt-PT", "sv-SE", "sv", "nb-NO", "fi-FI", "cs-CZ", "sk-SK", "hu-HU", "lt-LT", "lv-LV", "sq-AL", "hy-AM", "ka", "af"] {
            assert_eq!(shown(code), ("1,50 MB".into(), "2\u{a0}516\u{a0}582 bytes".into()), "{code}");
        }
        assert_eq!(shown("sr-Cyrl"), ("1,50 МБ".into(), "2.516.582 бајтова".into()), "Serbian has a point there, not a space");
        assert_eq!(size_in(1, true, false, false, units_for("de-DE").as_ref()), "1 byte");
        assert_eq!(size_in(1536, true, false, true, units_for("de-DE").as_ref()), "1,50 KiB");
        // a decimal point, as in English
        for code in ["en-GB", "es-419", "fil-PH", "ms-MY", "th-TH", "ja-JP", "ko-KR", "hi-IN", "zh-Hant"] {
            assert!(units_for(code).is_none(), "{code}");
        }
    }

    #[test]
    fn polish_writes_a_decimal_comma_and_b_and_the_mac_codes_count() {
        let pl = units_for("pl-PL").unwrap();
        assert_eq!(size_in(1536 * 1024, true, false, false, Some(&pl)), "1,50 MB");
        assert_eq!(size_in(0, true, false, false, Some(&pl)), "0 B");
        assert_eq!(size_in(1536, true, false, true, Some(&pl)), "1,50 KiB");
        assert_eq!(units_for("pl"), Some(pl));
        assert_eq!(units_for("ru"), units_for("ru-RU"));
        assert_eq!(units_for("sr"), units_for("sr-Cyrl"));
        assert!(units_for("zh-Hans").is_none());
        assert!(units_for("sr-Latn").is_none(), "Latin-script Serbian keeps KB, MB");
    }

    #[test]
    fn arabic_has_its_own_size_names_and_keeps_the_decimal_point() {
        let ar = units_for("ar").expect("Arabic has its own size names");
        let shown = |bytes: u64| size_in(bytes, true, false, false, Some(&ar));
        // one word for every number, as Windows writes it
        assert_eq!(shown(0), "0 بايت");
        assert_eq!(shown(1), "1 بايت");
        assert_eq!(shown(1023), "1023 بايت");
        // 100 and more has no decimals
        assert_eq!(shown(340 << 10), "340 كيلوبايت");
        assert_eq!(shown(1536 << 10), "1.50 ميغابايت");
        assert_eq!(shown(2_254_857_830), "2.10 غيغابايت");
        assert_eq!(shown(1536 << 30), "1.50 تيرابايت");
        assert_eq!(shown(1536 << 40), "1.50 بيتابايت");
        assert_eq!(size_in(1_500_000, true, true, false, Some(&ar)), "1.50 ميغابايت", "powers of 1000 have the same names");
        assert_eq!(size_in(1536, true, false, true, Some(&ar)), "1.50 KiB", "the IEC names stay Latin");
        // the others keep what they had
        assert_eq!(units_for("ru-RU").unwrap().mark, ',');
        assert_eq!(units_for("pl-PL").unwrap().mark, ',');
        assert!(units_for("fa-IR").is_none() && units_for("he-IL").is_none(), "Persian and Hebrew keep KB, MB");
    }

    #[test]
    fn a_size_that_rounds_up_to_the_base_moves_to_the_next_unit() {
        // issue 1271: 1 MiB - 1 is 1023.999 KB, which was shown as "1024 KB"
        assert_eq!(size_in((1 << 20) - 1, true, false, false, None), "1.00 MB");
        assert_eq!(size_in(1 << 20, true, false, false, None), "1.00 MB");
        // the decimal units too: 999.96 KB is not "1000 KB"
        assert_eq!(size_in(999_960, true, true, false, None), "1.00 MB");
        // one that does not reach the base keeps its unit
        assert_eq!(size_in(1000 * 1024, true, false, false, None), "1000 KB");
        // a value just under a decimal tier rounds into it, and then reads as that tier does:
        // 99.96 KB is "100 KB", not "100.0 KB", and 9.996 KB is "10.0 KB", not "10.00 KB"
        assert_eq!(size_in(102_359, true, false, false, None), "100 KB");
        assert_eq!(size_in(10_236, true, false, false, None), "10.0 KB");
        assert_eq!(size_in(99_960, true, true, false, None), "100 KB");
        assert_eq!(size_in(9_996, true, true, false, None), "10.0 KB");
    }
}

/// A file time in the chosen [`DateStyle`].
pub fn datetime(ms: i64) -> String {
    // (the clock's UTC reading is the same number as the local one's timestamp, and costs a system time call: `Local::now` also asked
    // Windows for the time zone of the year, for every cell of every frame)
    let now = chrono::Utc::now().timestamp_millis();
    let (style, en) = (date_style(), ENGLISH.load(Ordering::Relaxed));
    // A list draws the same few dozen dates again at every frame of a scroll (300 a second on a fast screen), and each one cost
    // three calls into Windows' regional-format code. The text is kept for a second: a "5 min ago" is at most a second old, a
    // changed date format or language is seen at once because they are part of the key.
    thread_local! {
        static KEPT: std::cell::RefCell<Vec<Option<(i64, u8, bool, i64, String)>>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let stamp = now.div_euclid(1000);
    let slot = (((ms as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 54) as usize;
    KEPT.with(|k| {
        let mut k = k.borrow_mut();
        if k.is_empty() {
            k.resize(1024, None);
        }
        if let Some((m, s, e, st, text)) = &k[slot]
            && *m == ms
            && *s == style as u8
            && *e == en
            && *st == stamp
        {
            return text.clone();
        }
        let text = datetime_with(ms, style, now, en);
        k[slot] = Some((ms, style as u8, en, stamp, text.clone()));
        text
    })
}

/// Always the full local date-time "05.11.2026 03:51" (details, tooltips).
pub fn datetime_full(ms: i64) -> String {
    datetime_with(ms, DateStyle::Local, 0, false)
}

/// The DOS epoch: a file with no stored time arrives as local midnight on 1 January 1980 from FAT volumes and ZIP entries.
/// Explorer leaves that field blank (issue 4545). Only the exact epoch is blank here. A real time later that day still shows.
fn is_dos_epoch(dt: &chrono::DateTime<Local>) -> bool {
    dt.year() == 1980 && dt.month() == 1 && dt.day() == 1 && dt.hour() == 0 && dt.minute() == 0 && dt.second() == 0 && dt.timestamp_subsec_millis() == 0
}

/// The date alone, "05.11.2026", in the system's own short date: a day heading, a "last modified on" line.
pub fn date(ms: i64) -> String {
    // Only 0 is "no time": a negative one is a real date before 1970 (issue 2615), and NTFS goes back to 1601.
    if ms == 0 {
        return String::new();
    }
    let chrono::LocalResult::Single(dt) = Local.timestamp_millis_opt(ms) else { return String::new() };
    if is_dos_epoch(&dt) {
        return String::new();
    }
    local_date(&dt)
}

fn datetime_with(ms: i64, style: DateStyle, now: i64, en: bool) -> String {
    // Only 0 is "no time": a negative one is a real date before 1970 (issue 2615), and NTFS goes back to 1601.
    if ms == 0 {
        return String::new();
    }
    let chrono::LocalResult::Single(dt) = Local.timestamp_millis_opt(ms) else { return String::new() };
    if is_dos_epoch(&dt) {
        return String::new();
    }
    match style {
        DateStyle::Universal => dt.format("%Y-%m-%d %H:%M").to_string(),
        DateStyle::Local => local(&dt),
        DateStyle::Relative => {
            let secs = (now - ms) / 1000;
            let (kind, n) = match secs {
                s if s < 0 => return local(&dt),
                s if s < 45 => return relative(Relative::Now, 0, en),
                // (rounded to the nearest minute, and 60 of them is the hour it rounds to)
                s if s < 3600 => match ((s + 30) / 60).max(1) {
                    60 => (Relative::Hour, 1),
                    n => (Relative::Minute, n),
                },
                s if s < 86_400 => (Relative::Hour, s / 3600),
                s if s < 7 * 86_400 => (Relative::Day, s / 86_400),
                _ => return local(&dt),
            };
            relative(kind, n, en)
        }
    }
}

/// Windows FILETIME (100ns since 1601) → Unix ms.
pub fn filetime_to_unix_ms(ft: u64) -> i64 {
    if ft == 0 {
        return 0;
    }
    (ft / 10_000) as i64 - 11_644_473_600_000
}

/// Formats a media duration in whole seconds as a player clock (`"0:07"`, `"3:25"`, `"1:02:45"`, `"26:10:05"`).
/// Pure and language-agnostic: hours continue past 24 rather than rolling into localized day words.
pub fn duration(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// Converts a sum of Windows `System.Media.Duration` 100-nanosecond ticks to rounded whole seconds.
/// Returns `None` for zero; positive sub-second durations clamp to `1` so short clips never show `"0:00"`.
pub fn duration_secs_from_100ns(ticks: u64) -> Option<u64> {
    if ticks == 0 {
        return None;
    }
    Some((ticks.saturating_add(5_000_000) / 10_000_000).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(size(0), "0 bayt");
        assert_eq!(size(1023), "1023 bayt");
        assert_eq!(size(1024), "1,00 KB");
        assert_eq!(size(1536), "1,50 KB");
        assert_eq!(size(10 * 1024 * 1024 + 1), "10,0 MB");
        assert_eq!(size(500 * 1024 * 1024 * 1024), "500 GB");
    }

    #[test]
    fn relative_and_formats() {
        let now = 1_800_000_000_000i64;
        // nothing handed over yet: the words follow the `en` flag, as they did before `set_relative_words`
        assert_eq!(datetime_with(now - 10_000, DateStyle::Relative, now, false), "az önce");
        assert_eq!(datetime_with(now - 5 * 60_000, DateStyle::Relative, now, false), "5 dakika önce");
        assert_eq!(datetime_with(now - 3 * 3_600_000, DateStyle::Relative, now, true), "3 h ago");
        // minutes are rounded to the nearest one, so the last half minute of the hour is an hour, not "60 min ago"
        assert_eq!(datetime_with(now - 3_569_000, DateStyle::Relative, now, true), "59 min ago");
        assert_eq!(datetime_with(now - 3_570_000, DateStyle::Relative, now, true), "1 h ago");
        assert_eq!(datetime_with(now - 3_599_000, DateStyle::Relative, now, true), "1 h ago");
        assert_eq!(datetime_with(now - 2 * 86_400_000, DateStyle::Relative, now, false), "2 gün önce");
        assert!(datetime_with(now - 30 * 86_400_000, DateStyle::Relative, now, false).contains('.'));
        assert_eq!(datetime_with(now, DateStyle::Universal, now, false).len(), 16);
        // and once the UI language hands its words over, they are the ones every relative time says, whatever `en` holds.
        // (one value for the whole process, so the fallback above is asked for first, in this same test)
        // (they are asked with the number: a word may change with it)
        fn german(kind: Relative, n: i64) -> &'static str {
            match kind {
                Relative::Day if n == 1 => "gestern",
                Relative::Now => "gerade eben",
                Relative::Minute => "vor {n} Min.",
                Relative::Hour => "vor {n} Std.",
                Relative::Day => "vor {n} Tagen",
            }
        }
        set_relative_words(german);
        for en in [false, true] {
            assert_eq!(datetime_with(now - 10_000, DateStyle::Relative, now, en), "gerade eben");
            assert_eq!(datetime_with(now - 5 * 60_000, DateStyle::Relative, now, en), "vor 5 Min.");
            assert_eq!(datetime_with(now - 3 * 3_600_000, DateStyle::Relative, now, en), "vor 3 Std.");
            assert_eq!(datetime_with(now - 2 * 86_400_000, DateStyle::Relative, now, en), "vor 2 Tagen");
            assert_eq!(datetime_with(now - 86_400_000, DateStyle::Relative, now, en), "gestern");
        }
        assert_eq!(size_with(1500, false, true, false), "1,50 KB");
        assert_eq!(size_with(1500, false, false, false), "1,46 KB");
        assert_eq!(size_with(1500, true, false, true), "1.46 KiB");
        assert_eq!(size_with(3 * 1024 * 1024 * 1024, true, false, true), "3.00 GiB");
        assert_eq!(size_with(512, true, false, true), "512 bytes");
    }

    #[test]
    fn filetime() {
        // 2000-01-01T00:00:00Z
        assert_eq!(filetime_to_unix_ms(125_911_584_000_000_000), 946_684_800_000);
        assert_eq!(filetime_to_unix_ms(0), 0);
    }

    /// The date alone is the system's own short date, with no time after it.
    #[test]
    fn a_date_has_no_time() {
        let ms = 1_800_000_000_000i64;
        let day = date(ms);
        assert!(!day.is_empty());
        assert!(!day.contains(':'), "no time: {day}");
        assert!(day.contains("2027") || day.contains("27"), "the year is there: {day}");
        assert_eq!(date(0), "");
        // A time before 1970 is a real date, not "no date" (issue 2615: a file date was empty for any year before 1970).
        // The earliest NTFS date is 1601-01-01; local time can put it a day either side, so only the day is checked.
        let oldest = datetime_with(-11_644_473_600_000, DateStyle::Universal, 0, false);
        assert!(oldest.starts_with("1601-01-01") || oldest.starts_with("1600-12-31"), "{oldest}");
        assert!(!date(-1_000_000_000_000).is_empty(), "a 1938 date is shown");
    }

    /// A list draws the same dates at every frame of a scroll: the second time a date is asked for, the kept text comes back, and it is
    /// the text the formatter writes (a date that is not kept must still be right: the slot is shared by dates that hash alike).
    #[test]
    fn a_date_asked_for_twice_is_the_same_text_and_a_neighbour_does_not_get_it() {
        let ms = chrono::Utc::now().timestamp_millis() - 40 * 86_400_000;
        let first = datetime(ms);
        assert_eq!(first, datetime(ms));
        let other = ms - 123 * 86_400_000;
        assert_ne!(datetime(other), first);
        assert_eq!(datetime(ms), first, "the other date did not spoil this one");
        assert_eq!(datetime(0), "", "no time stays empty");
    }

    /// A file with no stored time shows no date. It arrives as the DOS epoch and Explorer leaves the field blank (issue 4545).
    #[test]
    fn the_dos_epoch_is_no_date() {
        let epoch = Local.with_ymd_and_hms(1980, 1, 1, 0, 0, 0).earliest().expect("local midnight on 1 January 1980").timestamp_millis();
        for style in [DateStyle::Relative, DateStyle::Local, DateStyle::Universal] {
            assert_eq!(datetime_with(epoch, style, 0, true), "", "the epoch is blank in {style:?}");
        }
        assert_eq!(date(epoch), "", "the epoch day is blank");
        assert!(!datetime_with(epoch + 30_000, DateStyle::Universal, 0, true).is_empty(), "a real time that morning still shows");
        assert!(!date(epoch + 86_400_000).is_empty(), "the next day still shows");
    }

    #[test]
    fn duration_formats_minutes_hours_and_multi_day_totals() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(7), "0:07");
        assert_eq!(duration(59), "0:59");
        assert_eq!(duration(60), "1:00");
        assert_eq!(duration(205), "3:25");
        assert_eq!(duration(3599), "59:59");
        assert_eq!(duration(3600), "1:00:00");
        assert_eq!(duration(3765), "1:02:45");
        assert_eq!(duration(94_205), "26:10:05");
    }

    #[test]
    fn duration_secs_from_100ns_rounds_and_clamps_subsecond() {
        assert_eq!(duration_secs_from_100ns(0), None);
        assert_eq!(duration_secs_from_100ns(1), Some(1));
        assert_eq!(duration_secs_from_100ns(4_000_000), Some(1));
        assert_eq!(duration_secs_from_100ns(14_999_999), Some(1));
        assert_eq!(duration_secs_from_100ns(15_000_000), Some(2));
        assert_eq!(duration_secs_from_100ns(50 * 16_000_000), Some(80));
        assert_eq!(duration_secs_from_100ns(u64::MAX), Some(u64::MAX / 10_000_000));
    }
}
