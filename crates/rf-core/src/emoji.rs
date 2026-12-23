//! Search spelling only. Display names and pasted sequences stay untouched.

use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut boundary = false;
    for c in text.nfkd().flat_map(char::to_lowercase) {
        match c {
            // Keep Indic vowels and viramas, kana voicing and joiners.
            '\u{300}'..='\u{36f}' | '\u{591}'..='\u{5bd}' | '\u{64b}'..='\u{65f}' | '\u{fe0f}' => continue,
            '\u{200c}' | '\u{200d}' => {}
            _ if c.is_alphanumeric() || is_combining_mark(c) => {}
            _ => {
                boundary = !out.is_empty();
                continue;
            }
        }
        if boundary {
            out.push(' ');
            boundary = false;
        }
        match c {
            'ß' => out.push_str("ss"),
            'ı' => out.push('i'),
            'ς' => out.push('σ'),
            'ł' => out.push('l'),
            'ø' => out.push('o'),
            'đ' => out.push('d'),
            'æ' => out.push_str("ae"),
            'œ' => out.push_str("oe"),
            _ => out.push(c),
        }
    }
    out
}

/// Compose locally so a dead key never changes the document's keyboard buffer.
pub fn compose(accent: char, next: &str) -> String {
    if next == " " {
        return accent.to_string();
    }
    let mark = match accent {
        '\u{60}' => '\u{300}',
        '´' | '\'' => '\u{301}',
        '^' => '\u{302}',
        '~' => '\u{303}',
        '¯' => '\u{304}',
        '˘' => '\u{306}',
        '˙' => '\u{307}',
        '¨' | '"' => '\u{308}',
        '˚' => '\u{30a}',
        '˝' => '\u{30b}',
        'ˇ' => '\u{30c}',
        '¸' => '\u{327}',
        '˛' => '\u{328}',
        c => c,
    };
    let mut chars = next.chars();
    if let Some(first) = chars.next()
        && let Some(joined) = unicode_normalization::char::compose(first, mark) {
        return format!("{joined}{}", chars.as_str());
    }
    format!("{accent}{next}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_share_a_spelling_across_layouts() {
        assert_eq!(fold(" KIRMIZI: İıiI… GÜNEŞ "), "kirmizi iiii gunes");
        assert_eq!(fold("Straße ẞ CAFÉ cafe\u{301} coração Ａ"), "strasse ss cafe cafe coracao a");
        assert_eq!(fold("हिन्दी"), "हिन्दी");
        assert_ne!(fold("が"), fold("か"));
    }

    #[test]
    fn a_spacing_accent_can_also_be_typed_literally() {
        assert_eq!(compose('´', "e"), "é");
        assert_eq!(compose('^', " "), "^");
        assert_eq!(compose('^', "x"), "^x");
    }
}
