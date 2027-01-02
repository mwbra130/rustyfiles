//! The user's own order for characters, from the system's collation tables.
//!
//! The desktop's file managers sort names with the locale's collation (glibc's `strcoll`):
//! pinyin on a zh_CN system (白菜 above 苹果), kana in gojūon, and so on. `rf_core::sort`
//! compares names itself — digit runs as numbers, weights for the ASCII signs — and a code
//! point says nothing about the order of Han or kana, so the app installs [`compare_chars`]
//! there at startup. It is asked only about two characters the weights cannot place: both
//! sources must not have a say in one pair, or three names can form a cycle and the sort may
//! panic on it.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::ffi::{CStr, CString, c_char};
use std::rc::Rc;
use std::sync::OnceLock;

// The libc crate carries newlocale but not the key form of strcoll, so it is declared here:
// POSIX.1-2008, in glibc since forever.
unsafe extern "C" {
    fn strxfrm_l(dest: *mut c_char, src: *const c_char, n: usize, locale: libc::locale_t) -> usize;
}

/// A small multiply-xor hasher for the key cache: the keys are the program's own characters,
/// not user input, so the default hasher's attack resistance buys nothing and costs on every
/// comparison of a sort.
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
}

thread_local! {
    /// Each character's sort key, made once: a sort asks after the same few hundred characters
    /// again and again (a folder of Chinese names), and one key is a trip through the locale.
    static KEYS: RefCell<HashMap<char, Rc<[u8]>, BuildHasherDefault<FastHasher>>> = RefCell::new(HashMap::default());
}

/// Makes sure `c`'s key is in the cache, without handing it out: comparisons read it in place.
fn ensure_key(c: char) {
    if KEYS.with(|keys| keys.borrow().contains_key(&c)) {
        return;
    }
    let key: Rc<[u8]> = sort_key(user_locale(), c).into();
    KEYS.with(|keys| keys.borrow_mut().insert(c, key));
}

/// Orders two characters by their cached keys, compared where they sit.
fn compare_keys(a: char, b: char) -> Ordering {
    ensure_key(a);
    ensure_key(b);
    KEYS.with(|keys| {
        let keys = keys.borrow();
        keys.get(&a).cmp(&keys.get(&b))
    })
}

/// Orders two characters the way the user's locale does, which is how the desktop orders them.
/// Capitals count as their small letter, as in the weights: a locale that puts the Greek ς between σ
/// and Σ would let three names form a cycle, and the sort panics on one (#8100).
pub fn compare_chars(a: char, b: char) -> Ordering {
    let small = |c: char| c.to_lowercase().next().unwrap_or(c);
    let (a, b) = (small(a), small(b));
    if a == b {
        return Ordering::Equal;
    }
    compare_keys(a, b)
}

/// Orders two short texts the way the user's locale does, character by character. The group
/// headers of "Group by › Name" use it, so an accented initial sits by its letter.
pub fn compare_strs(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.chars(), b.chars());
    loop {
        match (ai.next(), bi.next()) {
            (Some(x), Some(y)) => {
                let ord = compare_keys(x, y);
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

#[cfg(test)]
fn compare_with(a: &str, b: &str, key_of: impl Fn(char) -> Rc<[u8]>) -> Ordering {
    let (mut ai, mut bi) = (a.chars(), b.chars());
    loop {
        match (ai.next(), bi.next()) {
            (Some(x), Some(y)) => {
                let ord = key_of(x).cmp(&key_of(y));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

/// The collation the environment names (LC_ALL, then LC_COLLATE, then LANG), made once and
/// kept for the process: a locale object is immutable, so every thread can ask it at once,
/// and nothing here touches the process-wide locale other code may set for itself. Null when
/// the environment names a locale this system does not carry — then there is no collation
/// to ask, as for every other program on the machine, and characters keep code point order.
fn user_locale() -> libc::locale_t {
    static LOCALE: OnceLock<usize> = OnceLock::new();
    *LOCALE.get_or_init(|| locale_named(c"") as usize) as libc::locale_t
}

/// One named locale's collation, or null where the system does not carry it. The object is
/// deliberately never freed: it is made once and asked for the life of the process.
fn locale_named(name: &CStr) -> libc::locale_t {
    // SAFETY: name is a NUL-terminated locale name ("" for the environment's), and a null
    // base asks for a fresh object rather than changing one someone else holds.
    unsafe { libc::newlocale(libc::LC_COLLATE_MASK, name.as_ptr(), std::ptr::null_mut()) }
}

/// The character's sort key in `locale`: the bytes whose memcmp order is the collation's
/// order (`strxfrm_l`, the key form of `strcoll`). The locale is a parameter so a test can
/// ask for one (zh_CN's pinyin) whatever locale this machine runs.
fn sort_key(locale: libc::locale_t, c: char) -> Vec<u8> {
    let mut utf8 = [0u8; 4];
    let Ok(src) = CString::new(c.encode_utf8(&mut utf8).as_bytes()) else {
        // (the NUL character has no C string: the code point, as below)
        return (c as u32).to_be_bytes().to_vec();
    };
    if locale.is_null() {
        // (no key: the code point, so the order stays total and this shows up as itself)
        return (c as u32).to_be_bytes().to_vec();
    }
    // SAFETY: src is a NUL-terminated string and locale is a live locale object; a null
    // destination with size 0 only asks how long the key is.
    let need = unsafe { strxfrm_l(std::ptr::null_mut(), src.as_ptr(), 0, locale) };
    if need == 0 {
        return (c as u32).to_be_bytes().to_vec();
    }
    let mut buf = vec![0u8; need + 1];
    // SAFETY: buf has room for the key and its terminator.
    let written = unsafe { strxfrm_l(buf.as_mut_ptr().cast(), src.as_ptr(), buf.len(), locale) };
    if written == 0 || written > need {
        return (c as u32).to_be_bytes().to_vec();
    }
    buf.truncate(written);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A named locale, where this system carries it. Windows carries every locale's tables,
    /// so the rf-win tests name theirs outright; Linux carries only the ones the system
    /// generated, so a test that names one sits out where it is missing.
    fn named(name: &CStr) -> Option<libc::locale_t> {
        let locale = locale_named(name);
        (!locale.is_null()).then_some(locale)
    }

    /// zh_CN's order, asked for by name, so the test says what it is about (pinyin) on
    /// whatever locale the machine running it has.
    fn zh_locale() -> Option<libc::locale_t> {
        static LOCALE: OnceLock<usize> = OnceLock::new();
        let locale = *LOCALE.get_or_init(|| locale_named(c"zh_CN.UTF-8") as usize);
        (locale != 0).then_some(locale as libc::locale_t)
    }

    fn zh(a: char, b: char) -> Ordering {
        // only asked after the test has checked the locale is there
        sort_key(zh_locale().unwrap_or(std::ptr::null_mut()), a)
            .cmp(&sort_key(zh_locale().unwrap_or(std::ptr::null_mut()), b))
    }

    /// A name order, as the app sorts with this collator installed.
    fn cmp(a: &str, b: &str) -> Ordering {
        rf_core::sort::natural_cmp_with(zh, a, b)
    }

    /// Group initials, in the order of the language the test names.
    fn cmp_in(locale: libc::locale_t, a: &str, b: &str) -> Ordering {
        compare_with(a, b, |c| sort_key(locale, c).into())
    }

    #[test]
    fn group_initials_follow_the_language_not_the_code_point() {
        let Some(es) = named(c"es_ES.UTF-8") else { return };
        // a code point puts "É" and "Ñ" after "Z"; Spanish keeps them by "E" and "N"
        assert_eq!(cmp_in(es, "É", "Z"), Ordering::Less);
        assert_eq!(cmp_in(es, "Ñ", "Z"), Ordering::Less);
        assert_eq!(cmp_in(es, "E", "É"), Ordering::Less);
        assert_eq!(cmp_in(es, "É", "F"), Ordering::Less);
        assert_eq!(cmp_in(es, "N", "Ñ"), Ordering::Less);
        assert_eq!(cmp_in(es, "Ñ", "O"), Ordering::Less);
    }

    #[test]
    fn the_scripts_a_code_point_cannot_order() {
        if zh_locale().is_none() {
            return;
        }
        // pinyin, as the desktop has it on a zh_CN system: bai, da, dian, huo, ping
        assert_eq!(cmp("白", "大"), Ordering::Less);
        assert_eq!(cmp("大", "电"), Ordering::Less);
        assert_eq!(cmp("火", "苹"), Ordering::Less);
        // the code point order is another one (苹 U+82F9 is above 白 U+767D)
        assert_eq!(cmp("苹", "白"), Ordering::Greater);
        // Han after the Latin letters and the digits, as the desktop has them: a pair that
        // straddles the two blocks is the weights' to decide, the collation only hears about
        // Han on both sides
        assert_eq!(cmp("苹", "Z"), Ordering::Greater);
        assert_eq!(cmp("苹", "9"), Ordering::Greater);
    }

    #[test]
    fn a_pair_the_weights_place_is_never_asked_of_the_collation() {
        if zh_locale().is_none() {
            return;
        }
        // the desktop puts a sign before a digit (`会议：` above `会议3`), the weights put the
        // digit first: one source of order per pair, so the weights win here. The sign's own
        // follow-up, not something to mix in (it would let three names form a cycle).
        assert_eq!(cmp("：", "3"), Ordering::Greater);
        // accented letters keep the weights' place as well: after z, not beside e
        assert_eq!(cmp("é", "f"), Ordering::Greater);
        assert_eq!(cmp("é", "e"), Ordering::Greater);
    }

    /// The order has to be total: `sort_unstable_by` is allowed to panic on one that is not,
    /// and three names are enough to show it. One source of order per pair is what keeps it
    /// so; this walks every triple of an alphabet the two sources disagree about, prefixes
    /// and digit runs included. It runs in whatever locale this machine has, the C one
    /// included, because totality is owed in all of them.
    #[test]
    fn the_order_is_total_over_every_triple_of_a_mixed_alphabet() {
        const ALPHABET: [&str; 25] = [
            "-", "'", "_", "=", ":", "0", "3", "9", "a", "Z", "é", "ö", "白", "大", "苹", "あ", "。", "a1", "a01", "白1",
            "白-", "a-", "σχ", "ς", "Σα",
        ];
        for x in ALPHABET {
            for y in ALPHABET {
                let xy = rf_core::sort::natural_cmp_with(compare_chars, x, y);
                assert_eq!(
                    xy,
                    rf_core::sort::natural_cmp_with(compare_chars, y, x).reverse(),
                    "{x} vs {y} disagrees with {y} vs {x}"
                );
                for z in ALPHABET {
                    if xy == Ordering::Greater {
                        continue;
                    }
                    let yz = rf_core::sort::natural_cmp_with(compare_chars, y, z);
                    if yz == Ordering::Greater {
                        continue;
                    }
                    let xz = rf_core::sort::natural_cmp_with(compare_chars, x, z);
                    assert_ne!(xz, Ordering::Greater, "{x} <= {y} <= {z}, but {x} > {z}");
                }
            }
        }
    }

    #[test]
    fn whole_names_in_the_order_the_locale_gives() {
        if zh_locale().is_none() {
            return;
        }
        let mut names =
            vec!["苹果.txt", "Zebra.txt", "电脑10.txt", "大米10.txt", "白菜.txt", "火车.txt", "大米9.txt", "电脑2.txt"];
        names.sort_by(|a, b| rf_core::sort::natural_cmp_with(zh, a, b));
        assert_eq!(
            names,
            vec![
                "Zebra.txt",
                "白菜.txt",
                "大米9.txt",
                "大米10.txt",
                "电脑2.txt",
                "电脑10.txt",
                "火车.txt",
                "苹果.txt",
            ]
        );
    }
}
