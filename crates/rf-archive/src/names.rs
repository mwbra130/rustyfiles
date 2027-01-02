//! ZIP entry names. Entries without the UTF-8 flag are in the creating PC's OEM code page:
//! Explorer's "Compressed (zipped) folder" on Turkish Windows writes CP857, so the `zip` crate's
//! CP437 fallback turns "Şirket" into "×irket". Decode like Explorer does instead.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::OnceLock;

#[cfg(windows)]
use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_IDEFAULTCODEPAGE, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
#[cfg(windows)]
use windows::core::{BOOL, PCSTR, PCWSTR};

/// The user locale's traditional OEM code page (857 for tr-TR, 437 for en-US). Deliberately
/// not `GetOEMCP()`: with "Use Unicode UTF-8 for worldwide language support" enabled that is
/// 65001, but old archives were still written in the legacy page.
#[cfg(windows)]
pub fn legacy_oem_codepage() -> u32 {
    static CP: OnceLock<u32> = OnceLock::new();
    *CP.get_or_init(|| {
        let mut buf = [0u16; 8];
        let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IDEFAULTCODEPAGE, Some(&mut buf)) };
        let cp = if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]).trim().parse().unwrap_or(437) } else { 437 };
        if cp == 0 || cp == 65001 { 437 } else { cp }
    })
}

#[cfg(windows)]
fn decode_codepage(raw: &[u8], cp: u32) -> Option<String> {
    let n = unsafe { MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, None) };
    if n <= 0 {
        return None;
    }
    let mut out = vec![0u16; n as usize];
    let n = unsafe { MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), raw, Some(&mut out)) };
    (n > 0).then(|| String::from_utf16_lossy(&out[..n as usize]))
}

/// Off Windows there is no OEM code page setting; take the one Windows would use for the
/// user's language (LC_ALL / LC_CTYPE / LANG, then the macOS preferred languages), since the
/// archives in question were made on Windows PCs of that language.
#[cfg(not(windows))]
pub fn legacy_oem_codepage() -> u32 {
    static CP: OnceLock<u32> = OnceLock::new();
    *CP.get_or_init(|| {
        let lang = env_language().or_else(|| apple_languages().into_iter().next()).unwrap_or_default().to_ascii_lowercase();
        oem_codepage_for_locale(&lang)
    })
}

#[cfg(not(windows))]
fn env_language() -> Option<String> {
    ["LC_ALL", "LC_CTYPE", "LANG"].iter().filter_map(|v| std::env::var(v).ok()).find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

#[cfg(not(windows))]
fn apple_languages() -> Vec<String> {
    // `defaults read -g AppleLanguages` prints `( "tr-TR", "en-US" )`
    let out = std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLanguages"]).output();
    let text = out.ok().and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    text.split('"').skip(1).step_by(2).map(str::to_string).collect()
}

/// [`oem_codepage_for_language`] of a whole locale, in lower case ("zh_tw.utf-8", "zh-hant-hk"): Chinese has two pages, and the
/// traditional letters of Taiwan, Hong Kong and Macau are in the other one.
#[cfg(not(windows))]
fn oem_codepage_for_locale(locale: &str) -> u32 {
    let traditional = |part: &str| matches!(part, "tw" | "hk" | "mo" | "hant");
    if locale.starts_with("zh") && locale.split(['_', '-', '.', '@']).any(traditional) {
        return 950;
    }
    oem_codepage_for_language(locale.get(..2).unwrap_or(""))
}

/// Windows' default OEM code page per language (LOCALE_IDEFAULTCODEPAGE).
#[cfg(not(windows))]
fn oem_codepage_for_language(lang: &str) -> u32 {
    match lang {
        "tr" => 857,
        "ru" | "uk" | "be" | "bg" | "sr" | "mk" | "kk" | "ky" | "tt" => 866,
        "el" => 737,
        "pl" | "cs" | "sk" | "hu" | "hr" | "sl" | "ro" | "bs" | "sq" => 852,
        "lt" | "lv" | "et" => 775,
        "he" => 862,
        "ar" | "fa" | "ur" => 720,
        "pt" => 850,
        "de" | "fr" | "es" | "it" | "nl" | "da" | "nb" | "nn" | "no" | "sv" | "fi" | "is" | "ca" | "eu" | "gl" => 850,
        "th" => 874,
        "ja" => 932,
        "zh" => 936,
        "ko" => 949,
        "vi" => 1258,
        _ => 437,
    }
}

#[cfg(not(windows))]
fn decode_codepage(raw: &[u8], cp: u32) -> Option<String> {
    match oem_cp::code_table::DECODING_TABLE_CP_MAP.get(&(cp as u16)) {
        Some(table) => Some(table.decode_string_lossy(raw)),
        // (the tables hold only the pages with one byte a letter)
        None => EAST_ASIAN.get().and_then(|read| read(cp, raw)),
    }
}

#[cfg(not(windows))]
static EAST_ASIAN: OnceLock<fn(u32, &[u8]) -> Option<String>> = OnceLock::new();

/// Sets, once, what reads a name in one of the code pages with two bytes a letter: 932, 936, 949 and 950 (rf-core's
/// `legacynames::east_asian`, which this crate can't reach). Windows reads them itself.
#[cfg(not(windows))]
pub fn set_east_asian_names(f: fn(u32, &[u8]) -> Option<String>) {
    let _ = EAST_ASIAN.set(f);
}

/// The bytes a ZIP's password may stand for, best first: UTF-8, then the code pages of the user's region. WHY (issue 6662): a ZIP does
/// not say how its password was turned into bytes. We and many others take UTF-8, but 7-Zip on Windows takes the OEM page and other
/// programs the ANSI one, so an archive of theirs with a password such as "şifre" or "密码" was called wrong. A password in plain
/// English letters is the same bytes in all of them, and a page that lacks one of the letters is left out.
pub(crate) fn password_bytes(password: &str) -> Vec<Vec<u8>> {
    let mut out = vec![password.as_bytes().to_vec()];
    if !password.is_ascii() {
        for cp in password_codepages() {
            if let Some(b) = encode_codepage(password, cp).filter(|b| !out.contains(b)) {
                out.push(b);
            }
        }
    }
    out
}

/// The ANSI code page of the user's region; 0 when it has none.
#[cfg(windows)]
fn ansi_codepage() -> u32 {
    let mut buf = [0u16; 8];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_IDEFAULTANSICODEPAGE, Some(&mut buf)) };
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]).trim().parse().unwrap_or(0) } else { 0 }
}

/// The user's OEM page and, on Windows, the ANSI one (857 and 1254 for tr-TR; both 936 for zh-CN).
#[cfg(windows)]
fn password_codepages() -> Vec<u32> {
    let ansi = ansi_codepage();
    let mut out = vec![legacy_oem_codepage()];
    if ansi != 0 && ansi != 65001 && ansi != out[0] {
        out.push(ansi);
    }
    out
}

/// Off Windows: the OEM and the ANSI page Windows has for each of the user's languages. WHY all of them: a Mac in English whose
/// second language is Polish (en-PL, pl-PL) has no Polish letter in the pages of the first one.
#[cfg(not(windows))]
fn password_codepages() -> Vec<u32> {
    static CPS: OnceLock<Vec<u32>> = OnceLock::new();
    CPS.get_or_init(|| codepages_for_languages(env_language().into_iter().chain(apple_languages()))).clone()
}

#[cfg(not(windows))]
fn codepages_for_languages(langs: impl Iterator<Item = String>) -> Vec<u32> {
    let mut langs: Vec<String> = langs.collect();
    if langs.is_empty() {
        // (no language set: the pages of English, as for names)
        langs.push(String::new());
    }
    let mut out = Vec::new();
    for lang in langs {
        let oem = oem_codepage_for_locale(&lang.to_ascii_lowercase());
        for cp in [oem, ansi_codepage_beside(oem)] {
            if !out.contains(&cp) {
                out.push(cp);
            }
        }
    }
    out
}

/// The ANSI page Windows uses in the regions that have this OEM page (LOCALE_IDEFAULTANSICODEPAGE).
#[cfg(not(windows))]
fn ansi_codepage_beside(oem: u32) -> u32 {
    match oem {
        852 => 1250,
        866 => 1251,
        737 => 1253,
        857 => 1254,
        862 => 1255,
        720 => 1256,
        775 => 1257,
        // (one page for both)
        874 | 932 | 936 | 949 | 950 | 1258 => oem,
        _ => 1252,
    }
}

/// `text` in a code page; `None` when the page lacks one of its characters.
#[cfg(windows)]
fn encode_codepage(text: &str, cp: u32) -> Option<Vec<u8>> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let mut lossy = BOOL(0);
    let n = unsafe { WideCharToMultiByte(cp, WC_NO_BEST_FIT_CHARS, &wide, None, PCSTR::null(), Some(&mut lossy)) };
    if n <= 0 || lossy.as_bool() {
        return None;
    }
    let mut out = vec![0u8; n as usize];
    let n = unsafe { WideCharToMultiByte(cp, WC_NO_BEST_FIT_CHARS, &wide, Some(&mut out), PCSTR::null(), None) };
    out.truncate(n.max(0) as usize);
    (!out.is_empty()).then_some(out)
}

#[cfg(not(windows))]
fn encode_codepage(text: &str, cp: u32) -> Option<Vec<u8>> {
    match oem_cp::code_table::ENCODING_TABLE_CP_MAP.get(&(cp as u16)) {
        Some(table) => oem_cp::encode_string_checked(text, table),
        // (the tables hold only the OEM pages with one byte a letter)
        None => PAGE_ENCODER.get().and_then(|write| write(cp, text)),
    }
}

#[cfg(not(windows))]
static PAGE_ENCODER: OnceLock<fn(u32, &str) -> Option<Vec<u8>>> = OnceLock::new();

/// Sets, once, what writes a text in the pages the tables of `oem_cp` lack: the ANSI ones and the Chinese, Japanese and Korean ones
/// (rf-core's `legacynames::encode`, which this crate can't reach). Windows writes them itself.
#[cfg(not(windows))]
pub fn set_page_encoder(f: fn(u32, &str) -> Option<Vec<u8>>) {
    let _ = PAGE_ENCODER.set(f);
}

/// Reads a name in a guessed code page; `None` when its bytes don't fit it.
pub type Decoder = Box<dyn Fn(&[u8]) -> Option<String> + Send + Sync>;

static GUESS: OnceLock<fn(&[&[u8]]) -> Option<Decoder>> = OnceLock::new();

/// Sets, once, what finds the code page of an archive's old names (rf-core's `legacynames::guess`, which this crate can't
/// reach). It gets all of them together and answers only when it is sure; without it the user's own region is taken.
pub fn set_name_guess(f: fn(&[&[u8]]) -> Option<Decoder>) {
    let _ = GUESS.set(f);
}

/// Names of this many bytes are enough to guess from.
const GUESS_BYTES: usize = 64 * 1024;

/// How one archive's names are read. WHY per archive (issue 5201): a name alone doesn't tell its code page, and a Chinese,
/// Japanese or Korean archive on a PC of another region was read in that region's page.
#[derive(Default)]
pub(crate) struct Names(Option<Decoder>);

impl Names {
    pub(crate) fn of(a: &rarchive::Archive) -> Names {
        Names::find(a.entries().iter().filter(|e| in_codepage(&e.raw_name, &e.name)).map(|e| e.raw_name.as_slice()))
    }

    pub(crate) fn of_zip<R: std::io::Read + std::io::Seek>(za: &mut zip::ZipArchive<R>) -> Names {
        let mut raw = Vec::new();
        for i in 0..za.len() {
            // an entry that can't be read is reported by the caller's own pass
            let Ok(f) = za.by_index_raw(i) else { continue };
            if f.name().is_ok_and(|n| in_codepage(f.name_raw(), &n)) {
                raw.push(f.name_raw().to_vec());
            }
        }
        Names::find(raw.iter().map(Vec::as_slice))
    }

    fn find<'a>(raw: impl Iterator<Item = &'a [u8]>) -> Names {
        // a Chinese, Japanese or Korean region stays the answer: the four are too alike to overrule it
        let Some(guess) = GUESS.get().filter(|_| !matches!(legacy_oem_codepage(), 932 | 936 | 949 | 950)) else {
            return Names::default();
        };
        let mut left = GUESS_BYTES;
        let sample: Vec<&[u8]> = raw
            .take_while(|n| {
                let more = left > 0;
                left = left.saturating_sub(n.len());
                more
            })
            .collect();
        Names(if sample.is_empty() { None } else { guess(&sample) })
    }

    /// The entry's name; `fallback` is the reader's own decoding.
    pub(crate) fn name<'a>(&self, raw: &[u8], fallback: Cow<'a, str>) -> Cow<'a, str> {
        let codepage = in_codepage(raw, &fallback);
        match &self.0 {
            Some(d) if codepage => match d(raw) {
                Some(s) => Cow::Owned(slashes(&s)),
                None => entry_name_checked(raw, fallback, codepage),
            },
            _ => entry_name_checked(raw, fallback, codepage),
        }
    }

    pub(crate) fn of_entry(&self, e: &rarchive::Entry) -> String {
        self.name(&e.raw_name, Cow::Borrowed(&e.name)).into_owned()
    }

    /// The entry's name is read in a guessed code page.
    pub(crate) fn guessed(&self, raw: &[u8], fallback: &str) -> bool {
        self.0.as_ref().is_some_and(|d| in_codepage(raw, fallback) && d(raw).is_some())
    }
}

/// The name is stored in some code page the archive doesn't name: not UTF-8, and not resolved by the reader.
fn in_codepage(raw: &[u8], fallback: &str) -> bool {
    if std::str::from_utf8(raw).is_ok() {
        return false;
    }
    // A resolved Unicode Path name is not the code page 437 reading of the header bytes and it
    // is the archive's own word for the entry, so keep it. The plain 437 reading means no
    // better name was stored and the header bytes still need the OEM page (#4346).
    // The reader drops a directory's trailing slash from the fallback while the header keeps
    // it (rarchive names a folder "Şirket", not "Şirket/"): compare without it, or every
    // legacy coded folder looks like a resolved Unicode Path name and stays CP437 mojibake.
    // It also turns every backslash into a slash, the second byte of a Shift JIS or Big5 letter
    // such as 表 or 功 included (PR 5974), so both are compared with slashes only.
    let plain = decode_codepage(raw, 437).map(|s| slashes(&s));
    plain.as_deref().map(|s| s.trim_end_matches('/')) == Some(slashes(fallback).trim_end_matches('/'))
}

/// A backslash in a decoded name separates folders, as a slash does.
fn slashes(name: &str) -> String {
    name.replace('\\', "/")
}

/// Best name for an entry: valid UTF-8 bytes are UTF-8 (flagged or not); a name the reader
/// already resolved from the Info-ZIP Unicode Path field stays as it is; anything else is the
/// legacy OEM code page; `fallback` (the reader's own decoding) if that fails too.
#[cfg(test)]
fn entry_name<'a>(raw: &[u8], fallback: Cow<'a, str>) -> Cow<'a, str> {
    let codepage = in_codepage(raw, &fallback);
    entry_name_checked(raw, fallback, codepage)
}

/// [`entry_name`] with the code page decision already made by the caller.
fn entry_name_checked<'a>(raw: &[u8], fallback: Cow<'a, str>, codepage: bool) -> Cow<'a, str> {
    if raw.is_ascii() {
        return fallback;
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return Cow::Owned(s.to_string());
    }
    if !codepage {
        return fallback;
    }
    match decode_codepage(raw, legacy_oem_codepage()) {
        Some(s) => Cow::Owned(slashes(&s)),
        None => fallback,
    }
}

/// The names of a tar as text, each asked for once and in the order of the archive ([`TarNames::name`]), so that the list, the
/// extraction, an edit and a conversion say the same.
///
/// WHY: a tar does not say how its names are written, and those of older Linux systems are not UTF-8. Every such letter was shown as
/// "\u{fffd}", so two files could have one name in the list, and deleting that one deleted both. Here two names that are not the same
/// bytes are never the same text.
#[derive(Default)]
pub(crate) struct TarNames {
    /// The paths shown so far, as hashes: there can be millions. (two paths of one hash only cost a name its letters)
    shown: HashSet<u64>,
    /// The names not shown as they are stored, by the path as stored, and the paths they are shown under.
    changed: HashMap<Vec<u8>, String>,
    changed_paths: HashSet<String>,
    /// The folder of the last name, as most have the same one as the name before.
    folder: Folder,
}

#[derive(Default, Clone)]
struct Folder {
    /// As it stands in the archive, and the same as text.
    raw: Vec<u8>,
    text: String,
    /// Both without what does not count in a path ("./", "//").
    path: Vec<u8>,
    text_path: String,
}

impl TarNames {
    pub(crate) fn name(&mut self, raw: &[u8]) -> String {
        let end = raw.iter().rposition(|b| *b != b'/').map_or(0, |i| i + 1);
        let last = raw[..end].iter().rposition(|b| *b == b'/').map_or(0, |i| i + 1);
        let mut at = if raw[..last] == self.folder.raw[..] { self.folder.clone() } else { Folder::default() };
        for piece in raw[at.raw.len()..].split_inclusive(|b| *b == b'/') {
            if at.raw.len() == last {
                self.folder = at.clone();
            }
            let part = piece.strip_suffix(b"/").unwrap_or(piece);
            if !part.is_empty() && part != b"." {
                at.path.extend_from_slice(part);
                let text = self.part(&at.path, &at.text_path, part);
                at.text += &text;
                at.text_path += &text;
                at.path.push(b'/');
                at.text_path.push('/');
            } else if !part.is_empty() {
                at.text.push('.');
            }
            if piece.len() > part.len() {
                at.text.push('/');
            }
            at.raw.extend_from_slice(piece);
        }
        at.text
    }

    /// The text of the name `part` at `path`, in the folder shown as `folder`.
    fn part(&mut self, path: &[u8], folder: &str, part: &[u8]) -> String {
        if let Some(text) = self.changed.get(path) {
            return text.clone();
        }
        let hash = |text: &str| {
            let mut h = DefaultHasher::new();
            (folder, text).hash(&mut h);
            h.finish()
        };
        let mut text = match std::str::from_utf8(part) {
            Ok(text) if self.changed_paths.is_empty() || !self.changed_paths.contains(&format!("{folder}{text}")) => {
                self.shown.insert(hash(text));
                return text.to_string();
            }
            Ok(_) => escaped(part),
            Err(_) => decode_tar(part).unwrap_or_else(|| escaped(part)),
        };
        let taken = |text: &str| self.shown.contains(&hash(text)) || self.changed_paths.contains(&format!("{folder}{text}"));
        if taken(&text) {
            text = escaped(part);
            while taken(&text) {
                text.push('%');
            }
        }
        self.shown.insert(hash(&text));
        self.changed_paths.insert(format!("{folder}{text}"));
        self.changed.insert(path.to_vec(), text.clone());
        text
    }

    /// The text of a path that was asked for before, such as the file a hard link leads to.
    pub(crate) fn known(&self, raw: &[u8]) -> String {
        let (mut path, mut text) = (Vec::new(), String::new());
        for part in raw.split(|b| *b == b'/').filter(|p| !p.is_empty() && *p != b".") {
            path.extend_from_slice(part);
            match self.changed.get(&path) {
                Some(t) => text += t,
                None => text += &String::from_utf8_lossy(part),
            }
            path.push(b'/');
            text.push('/');
        }
        text.pop();
        if raw.starts_with(b"/") { format!("/{text}") } else { text }
    }
}

/// The bytes that are no plain letters as "%FC", which any disk takes.
fn escaped(part: &[u8]) -> String {
    part.iter().map(|b| if b.is_ascii() { (*b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// A name of a tar in the user's own region; `None` when it does not read as a name there.
fn decode_tar(part: &[u8]) -> Option<String> {
    #[cfg(windows)]
    let text = decode_codepage(part, tar_codepage(ansi_codepage(), part))?;
    // (Western European, where a byte is the letter of its number)
    #[cfg(not(windows))]
    let text: String = part.iter().map(|b| *b as char).collect();
    let bad = |c: char| c.is_control() || matches!(c, '\u{fffd}' | '/' | '\\') || ('\u{e000}'..='\u{f8ff}').contains(&c);
    (!text.contains(bad)).then_some(text)
}

/// Linux wrote the ISO page of a region, which for Central Europe has some letters (ą, ś, ź, ľ, š, ť, ž) in other places than Windows'
/// page. The bytes 80 to 9F are letters in Windows' pages only.
#[cfg(windows)]
fn tar_codepage(ansi: u32, part: &[u8]) -> u32 {
    match ansi {
        0 | 65001 => 1252,
        1250 if !part.iter().any(|b| (0x80..0xA0).contains(b)) => 28592,
        cp => cp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_a_tar_that_are_not_the_same_bytes_are_never_the_same_text() {
        let mut n = TarNames::default();
        assert_eq!(n.name("./Müller/a.txt".as_bytes()), "./Müller/a.txt", "UTF-8 as it is");
        let first = n.name(b"M\xfcller.jpg");
        let second = n.name(b"M\xf6ller.jpg");
        assert!(first != second && !first.contains('\u{fffd}') && !second.contains('\u{fffd}'), "{first} {second}");
        // asked for again, in another spelling, and as a target
        assert_eq!((n.name(b"M\xfcller.jpg"), n.name(b"./M\xfcller.jpg")), (first.clone(), format!("./{first}")));
        assert_eq!((n.known(b"./M\xfcller.jpg"), n.known(b"Todo.txt")), (first.clone(), "Todo.txt".into()));
        // the same text in UTF-8, after it and before it
        assert_ne!(n.name(first.as_bytes()), first);
        assert_eq!(n.name(first.as_bytes()), escaped(first.as_bytes()));
        let mut n = TarNames::default();
        assert_eq!((n.name(first.as_bytes()), n.name(b"M\xfcller.jpg")), (first.clone(), "M%FCller.jpg".into()));
        // even when that is taken too
        let mut n = TarNames::default();
        n.name(b"M%FCller.jpg");
        n.name(first.as_bytes());
        assert_eq!(n.name(b"M\xfcller.jpg"), "M%FCller.jpg%");
        // folders, and the same name in two of them
        let mut n = TarNames::default();
        let (a, b) = (n.name(b"d\xfc/x\xf6"), n.name(b"d\xf6/x\xf6"));
        let (dir, file) = a.split_once('/').unwrap();
        assert_ne!(b.split_once('/').unwrap().0, dir);
        assert_eq!(b.split_once('/').unwrap().1, file);
        assert_eq!((n.name(b"d\xfc/"), n.name(b"d\xfc//x\xf6")), (format!("{dir}/"), format!("{dir}//{file}")));
        assert_eq!(n.known(b"d\xfc/x\xf6"), a);
        // every byte there is, twice
        let mut n = TarNames::default();
        let all: HashSet<String> = (1..=255u8).chain(1..=255).filter(|b| !b"/.".contains(b)).map(|b| n.name(&[b])).collect();
        assert_eq!(all.len(), 253);
    }

    #[test]
    #[cfg(windows)]
    fn a_name_of_an_old_linux_is_read_in_the_page_of_the_region() {
        for (ansi, raw, text) in [(1250, &b"zdj\xb1\xea"[..], "zdją\u{119}"), (1250, b"zdj\xb9\x9c", "zdjąś"), (1254, b"\xdeirket", "Şirket"), (65001, b"M\xfcller", "Müller")] {
            assert_eq!(decode_codepage(raw, tar_codepage(ansi, raw)).as_deref(), Some(text));
        }
    }

    /// Issue 6662.
    #[test]
    fn a_password_is_tried_in_the_code_pages_that_have_its_letters() {
        assert_eq!(password_bytes("gizli"), [b"gizli".to_vec()], "plain letters are the same everywhere");
        assert_eq!(password_bytes("şifre测")[0], "şifre测".as_bytes(), "UTF-8 first");
        assert_eq!(encode_codepage("şifre", 857), Some(vec![0x9F, b'i', b'f', b'r', b'e']));
        assert_eq!(encode_codepage("şifre", 437), None, "a letter that the page lacks is never replaced by another");
        #[cfg(windows)]
        assert_eq!(encode_codepage("密码", 936), Some(vec![0xC3, 0xDC, 0xC2, 0xEB]));
    }

    #[test]
    #[cfg(not(windows))]
    fn a_password_is_tried_in_both_pages_of_every_language_of_the_user() {
        let pages = |langs: &[&str]| codepages_for_languages(langs.iter().map(|l| l.to_string()));
        assert_eq!(pages(&["en-PL", "pl-PL"]), [437, 1252, 852, 1250]);
        assert_eq!(pages(&["pl_PL.UTF-8", "pl-PL"]), [852, 1250], "each page once");
        assert_eq!(pages(&["tr-TR"]), [857, 1254]);
        assert_eq!(pages(&["zh-Hant-TW", "ja-JP"]), [950, 932], "one page for both");
        assert_eq!(pages(&[]), [437, 1252], "no language set");
    }

    #[test]
    fn cp857_names() {
        // "Şirket ığüşöç" in CP857
        let raw = [0x9E, b'i', b'r', b'k', b'e', b't', b' ', 0x8D, 0xA7, 0x81, 0x9F, 0x94, 0x87];
        assert_eq!(decode_codepage(&raw, 857).as_deref(), Some("Şirket ığüşöç"));
        if legacy_oem_codepage() == 857 {
            // the fallback is the code page 437 reading of the same bytes
            assert_eq!(entry_name(&raw, Cow::Borrowed("₧irket ìºüƒöç")), "Şirket ığüşöç");
        }
        assert_eq!(entry_name("Şirket".as_bytes(), Cow::Borrowed("?")), "Şirket");
        assert_eq!(entry_name(b"plain.txt", Cow::Borrowed("plain.txt")), "plain.txt");
    }

    /// The tables of `oem_cp` have none of these pages, so on Linux a Chinese ZIP was shown in code page 437.
    #[test]
    #[cfg(not(windows))]
    fn a_page_with_two_bytes_a_letter_is_read_by_what_was_set() {
        set_east_asian_names(|cp, raw| (cp == 936 && raw == b"\xD2\xC7").then(|| "仪".to_string()));
        assert_eq!(decode_codepage(b"\xD2\xC7", 936).as_deref(), Some("仪"));
        assert_eq!(decode_codepage(b"\xD2\xC7", 949), None);
        for (locale, page) in [("zh_cn.utf-8", 936), ("zh_tw.utf-8", 950), ("zh-hant-hk", 950), ("zh-hans-cn", 936), ("ja_jp", 932), ("tr_tr.utf-8", 857), ("", 437)] {
            assert_eq!(oem_codepage_for_locale(locale), page, "{locale}");
        }
    }

    #[test]
    fn unicode_path_name_is_kept() {
        // Shift JIS header bytes for a Japanese folder name. The reader resolved the Unicode
        // Path field into the fallback and that name must not be decoded again as OEM bytes.
        let raw = [0x83, 0x65, 0x83, 0x58, 0x83, 0x67];
        assert_eq!(entry_name(&raw, Cow::Borrowed("テスト")), "テスト");
    }

    #[test]
    fn a_backslash_byte_is_a_letters_half_or_a_separator() {
        // 表.txt in Shift JIS (the second byte is a backslash); the reader has turned it into a slash
        assert!(in_codepage(b"\x95\x5C.txt", "ò/.txt"));
        assert!(in_codepage(b"\x95\x5C.txt", "ò\\.txt"));
        assert!(!in_codepage(b"\x95\x5C.txt", "表.txt"));
        // one that is still there after decoding does separate folders (dir\ş.txt in CP857)
        let names = Names(Some(Box::new(|n| decode_codepage(n, 857))));
        assert_eq!(names.name(b"dir\\\x9F.txt", Cow::Borrowed("dir/ƒ.txt")), "dir/ş.txt");
    }

    #[test]
    fn folder_entries_decode_like_files() {
        // "仪表电气部/" in GBK (CP936), without the UTF-8 flag. rarchive's fallback name drops the
        // trailing slash from a directory; the plain CP437 reading must still be recognized so the
        // folder is decoded in the OEM page like its files are.
        let raw = [0xD2, 0xC7, 0xB1, 0xED, 0xB5, 0xE7, 0xC6, 0xF8, 0xB2, 0xBF, b'/'];
        let fallback = Cow::Borrowed("╥╟▒φ╡τ╞°▓┐");
        if legacy_oem_codepage() == 936 {
            assert_eq!(entry_name(&raw, fallback), "仪表电气部/");
        }
        if legacy_oem_codepage() == 857 {
            // "Şirket/" in CP857 with the slash dropped from the reader's fallback
            let raw = [0x9E, b'i', b'r', b'k', b'e', b't', b'/'];
            let fallback = Cow::Borrowed("₧irket");
            assert_eq!(entry_name(&raw, fallback), "Şirket/");
        }
    }
}

#[cfg(test)]
mod live {
    /// `RF_ZIP857=<zip without UTF-8 flag, CP857 names>`: listing must show the Turkish names.
    #[test]
    fn lists_cp857_zip() {
        let Ok(p) = std::env::var("RF_ZIP857") else { return };
        let names: Vec<String> = crate::list(std::path::Path::new(&p)).unwrap().into_iter().map(|e| e.path).collect();
        eprintln!("{names:?}");
        assert!(names.iter().any(|n| n == "Şirket raporu.txt"), "{names:?}");
    }
}
