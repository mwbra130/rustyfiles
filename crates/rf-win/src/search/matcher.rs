//! Name matching for the searches: case-folded substrings, `*`/`?` globs and `ext:` words. Plain Rust, so the Linux build
//! uses this very file for its own walk (crates/rf-linux/src/search.rs) and both find the same names.

/// Case-folded for matching, through the shared search folding: dotless ı counts as i, the other
/// Turkish letters as their plain ones ("sarki" finds "Şarkı"), and Arabic vocalization, Tatweel
/// and decomposed names fold the way the folder filter folds them, so a name found there is found
/// here too.
pub(crate) fn fold(s: &str) -> Vec<char> {
    rf_core::entry::fold_search_chars(s)
}

pub(crate) enum Matcher {
    All,
    Substr(Vec<char>, Option<Vec<u8>>),
    Glob(Vec<char>, Option<(Vec<u8>, bool)>),
    /// `ext:pdf` words in the text: the extension is one of those, and the name matches what the other words ask.
    Ext(Box<Matcher>, rf_core::namefilter::NameFilter),
}

impl Matcher {
    pub(crate) fn new(pattern: &str) -> Self {
        if rf_core::namefilter::has_ext_word(pattern) {
            let f = rf_core::namefilter::parse(pattern);
            return Matcher::Ext(Box::new(Matcher::new(&f.name)), f);
        }
        let p = fold(pattern.trim());
        if p.is_empty() || p.iter().all(|&c| c == '*') {
            return Matcher::All;
        }
        // The folded query is fixed for the whole walk. Keep a byte form when every folded
        // letter is ASCII, so an ASCII name needs no allocation or character conversion.
        let ascii: Option<Vec<u8>> = p.iter().all(|c| c.is_ascii()).then(|| p.iter().map(|&c| c as u8).collect());
        if p.iter().any(|&c| c == '*' || c == '?') {
            let ascii = ascii.map(|p| {
                let suffix = p.first() == Some(&b'*') && !p[1..].contains(&b'*') && !p[1..].contains(&b'?');
                (p, suffix)
            });
            Matcher::Glob(p, ascii)
        } else {
            Matcher::Substr(p, ascii)
        }
    }

    pub(crate) fn is_match(&self, name: &str) -> bool {
        match self {
            Matcher::All => true,
            Matcher::Substr(p, ascii) => {
                if name.is_ascii() {
                    return ascii.as_ref().is_some_and(|n| {
                        let last = n[n.len() - 1];
                        name.as_bytes().windows(n.len()).any(|w| w[w.len() - 1].to_ascii_lowercase() == last && w.eq_ignore_ascii_case(n))
                    });
                }
                with_folded_name(name, |n| n.windows(p.len()).any(|w| w == p.as_slice()))
            }
            Matcher::Glob(p, ascii) => {
                if name.is_ascii() {
                    return ascii.as_ref().is_some_and(|(n, suffix)| {
                        if *suffix {
                            let suffix = &n[1..];
                            return name.len().checked_sub(suffix.len()).is_some_and(|at| name.as_bytes()[at..].eq_ignore_ascii_case(suffix));
                        }
                        glob_match_ascii(n, name.as_bytes())
                    });
                }
                with_folded_name(name, |n| glob_match(p, n))
            }
            Matcher::Ext(m, f) => f.ext_ok(name) && m.is_match(name),
        }
    }
}

// The same Unicode search fold as before, with scratch buffers reused within a worker thread.
// A huge synthetic input must not leave a huge buffer sitting on a long-lived thread.
fn with_folded_name<R>(name: &str, run: impl FnOnce(&[char]) -> R) -> R {
    if name.len() > 4096 {
        return run(&fold(name));
    }
    thread_local! {
        static NAME: std::cell::RefCell<(String, Vec<char>)> = const { std::cell::RefCell::new((String::new(), Vec::new())) };
    }
    NAME.with(|name_buffer| {
        let mut scratch = name_buffer.borrow_mut();
        let (text, chars) = &mut *scratch;
        rf_core::entry::fold_search_chars_into(name, text, chars);
        run(chars)
    })
}

/// `*` = any run (including empty), `?` = exactly one char. Iterative with backtracking.
pub(crate) fn glob_match(p: &[char], n: &[char]) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Same glob algorithm on bytes: for an ASCII name, a byte is exactly one character.
fn glob_match_ascii(p: &[u8], n: &[u8]) -> bool {
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while ni < n.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = ni;
            pi += 1;
        } else if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&n[ni])) {
            pi += 1;
            ni += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(pattern: &str, name: &str) -> bool {
        if rf_core::namefilter::has_ext_word(pattern) {
            let f = rf_core::namefilter::parse(pattern);
            return f.ext_ok(name) && reference(&f.name, name);
        }
        let p = fold(pattern.trim());
        if p.is_empty() {
            return true;
        }
        let n = fold(name);
        if p.iter().any(|&c| c == '*' || c == '?') {
            glob_match(&p, &n)
        } else {
            n.windows(p.len()).any(|w| w == p)
        }
    }

    #[test]
    fn prepared_matcher_keeps_the_same_results_for_all_scripts_and_patterns() {
        let long_name = format!("{}cafe\u{0301}.pdf", "A".repeat(5000));
        let names = ["", "a", "A*B", "a?b", "Doc_123.TXT", ".txt", "TXT", "Şarkı.mp3", "IŞIK.txt",
            "cafe\u{0301}.PDF", "café.pdf", "تَقْرِير ٢٠٢٦.pdf", "文件.txt", "αβ.jpg",
            "İşlem.txt", "ı.txt", "a*a?txt", "aaaaaaaaaz", long_name.as_str()];
        let patterns = ["", " ", "*", "**", "*.*", "?", "a", "A*B", "a?b", "*.TXT", "doc*??.txt",
            "*.PDF", "ext:txt", "ext:pdf cafe", "-ext:lnk", "a -ext:txt", "sarki", "ışık", "café", "cafe*",
            "تقرير", "2026", "ملف", "文件", "α", "α*", "*a*", "aaaaaaz"];
        for pattern in patterns {
            let matcher = Matcher::new(pattern);
            for name in names {
                assert_eq!(matcher.is_match(name), reference(pattern, name), "{pattern:?}, {name:?}");
            }
        }
    }
}
