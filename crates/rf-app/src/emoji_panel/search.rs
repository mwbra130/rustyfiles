//! A language change replaces the folded forms with the index.

use rf_core::emoji::fold;
use super::data::{Index, Words};

struct Terms {
    name: String,
    keywords: String,
    /// Where each word of `name` and `keywords` sits, worked out once when the index is built: a search
    /// runs on every keystroke and must not re-split every name and keyword list to answer.
    name_words: Vec<std::ops::Range<usize>>,
    keyword_words: Vec<std::ops::Range<usize>>,
}

fn word_ranges(s: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in s.char_indices() {
        if c == ' ' {
            out.push(start..i);
            start = i + 1;
        }
    }
    out.push(start..s.len());
    out
}

impl Terms {
    fn new(words: Words<'_>) -> Self {
        Self::folded(fold(words.name), fold(&words.keywords().collect::<Vec<_>>().join(" ")))
    }

    fn folded(name: String, keywords: String) -> Self {
        let name_words = word_ranges(&name);
        let keyword_words = word_ranges(&keywords);
        Self { name, keywords, name_words, keyword_words }
    }

    fn tier(&self, word: &str) -> u8 {
        if self.name_words.iter().any(|r| self.name[r.clone()].starts_with(word)) {
            1
        } else if self.keyword_words.iter().any(|r| self.keywords[r.clone()].starts_with(word)) {
            2
        } else if self.name.contains(word) || self.keywords.contains(word) {
            3
        } else {
            4
        }
    }
}

type Rank = (u8, bool, bool);

fn rank([local, en]: &[Terms; 2], query: &str, words: &[&str]) -> Option<Rank> {
    if local.name == query || en.name == query {
        return Some((0, false, local.name != query));
    }
    let (mut tier, mut local_tier) = (1, 1);
    for &word in words {
        let here = local.tier(word);
        local_tier = local_tier.max(here);
        tier = tier.max(here.min(en.tier(word)));
        if tier == 4 {
            return None;
        }
    }
    let phrase = local.name.starts_with(query) || en.name.starts_with(query);
    Some((tier, !phrase, local_tier > tier))
}

pub(super) struct Search(Vec<[Terms; 2]>);

pub(super) fn find(index: &Index, input: &str) -> Vec<usize> {
    let entries = index.entries();
    let literal = input.trim().replace('\u{fe0f}', "");
    if let Some(id) = entries.iter().position(|e| e.sequence.chars().filter(|c| *c != '\u{fe0f}').eq(literal.chars())) {
        return if entries[id].supported { vec![id] } else { Vec::new() };
    }
    let query = fold(input);
    if query.is_empty() {
        return Vec::new();
    }
    let words: Vec<_> = query.split(' ').collect();
    let search = index.search.get_or_init(|| Search((0..entries.len()).map(|id| {
        let (local, en) = index.words(id).unwrap();
        [Terms::new(local), Terms::new(en)]
    }).collect()));
    // Multiple tone spellings can be far from their base in Unicode order.
    let mut best = vec![None; entries.len()];
    // Whether a family base matches a typed word at tier 2 or better, asked once per family per query
    // instead of once per tone variant of it.
    let mut family_matches: Vec<Option<bool>> = vec![None; entries.len()];
    for (id, terms) in search.0.iter().enumerate() {
        if !entries[id].supported { continue; }
        let family = entries[id].family;
        // A short prefix such as "a" would otherwise turn hundreds of people
        // into their light variant ("açık"). The list always puts the base first.
        if id != family && !terms.iter().any(|t| t.name == query) {
            let family_ok = *family_matches[family].get_or_insert_with(|| {
                words.iter().any(|w| search.0[family].iter().any(|t| t.tier(w) <= 2))
            });
            if best[family].is_some_and(|(_, _, choice)| choice == family) || words.len() < 2 || !family_ok {
                continue;
            }
        }
        if let Some(score) = rank(terms, &query, &words) {
            let hit = (score, family, id);
            if best[family].is_none_or(|old| hit < old) {
                best[family] = Some(hit);
            }
        }
    }
    let mut hits: Vec<_> = best.into_iter().flatten().collect();
    hits.sort_unstable();
    hits.into_iter().map(|(_, _, id)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::data::cached;

    #[test]
    fn hidden_entries_are_absent_from_literal_and_word_matches() {
        let index = super::super::data::emoji_13();
        for q in ["🫠", "melting face", "😵‍💫", "🤝🏿"] {
            assert!(find(&index, q).is_empty(), "{q}");
        }
        assert_eq!(find(&index, "🤝")[0], find(&index, "handshake")[0]);
    }

    #[test]
    fn either_language_and_mixed_prefixes_find_the_same_local_choice() {
        let tr = cached("tr").unwrap();
        for q in ["kalp", "heart", "KIRMIZI", "kır kal", "kır hea", "red kal", "❤"] {
            let hits = find(&tr, q);
            assert!(hits.iter().any(|&id| tr.words(id).unwrap().0.name == "kırmızı kalp"), "{q}");
        }
        assert!(find(&tr, "heart zzzzzzz").is_empty());
        assert!(find(&tr, "...").is_empty());
        for q in ["a", "light", "hand"] {
            assert!(find(&tr, q).iter().all(|&id| tr.entries()[id].family == id));
        }
        let wave = find(&tr, "waving hand: light skin tone")[0];
        assert_eq!(&*tr.entries()[wave].sequence, "👋🏻");
        let family = tr.entries()[wave].family;
        assert_eq!(find(&tr, "waving hand").into_iter().filter(|&i| tr.entries()[i].family == family).collect::<Vec<_>>(), [family]);
    }

    #[test]
    fn a_better_english_tier_wins_then_phrase_then_language() {
        let terms = |name: &str, keywords: &str| Terms::folded(name.into(), keywords.into());
        let score = |local, en, kw| rank(&[terms(local, kw), terms(en, "")], "red", &["red"]).unwrap();
        let ordered = [
            score("red", "", ""), score("red fox", "red", ""), score("red fox", "", ""),
            score("fox red", "", ""), score("", "fox red", ""),
            score("", "", "fox red"), score("tired", "", ""),
        ];
        assert!(ordered.windows(2).all(|w| w[0] < w[1]), "{ordered:?}");
    }
}
