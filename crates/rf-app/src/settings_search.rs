//! The Settings search (notes/settings-redesign/design.md, section 3): what a query is made of, how it is held against every
//! setting's words, and how the settings found are ranked. Pure: the window gives it the settings as texts ([`Doc`]) and draws
//! what [`search`] returns.
//!
//! Until this, a setting was found only when every word of the query stood in its texts, and the results kept the pages' order.
//! So the questions people really type ("How to disable media pop up?", "One bar setting does not work") found nothing: they
//! are sentences, and no setting holds "how", "to" or "work" (faq-discord, faq-github R4). Here the little words fall away, the
//! verbs of wanting something on or off are not required, a typo is forgiven, the words people use for a setting count, and
//! the symptoms people report point at the setting that answers them.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::settings_spec::{LABELS, Shown};

/// A setting as the search sees it: its title and description as drawn (in the interface's language), and the words of the
/// page it is on (names and blurbs, shown and English: issue 3448).
#[derive(Debug, Clone, Default)]
pub(crate) struct Doc {
    pub title: String,
    pub desc: String,
    pub page: String,
    /// The keys its row shows now, where its texts name another (`settings_keys`, issue 6326).
    pub keys: String,
    /// The names of what can be chosen in it, as shown: a list's entries, a card's chips or boxes (issue 7195).
    pub choices: Vec<String>,
}

/// How a setting was found (design 3.2), the best last so that a greater one sorts first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Tier {
    /// All but one word of a query of three or more (tier 5): shown apart, under "Partly matching".
    Partly,
    /// A word only one of its choices holds ("End task"), the other words in the same choice or in its texts or its page's (issue 7195).
    Choice,
    /// Every word somewhere in its texts or its page's (tier 4).
    Anywhere,
    /// Every word in its title, the words people use for it, its old names or its field (tier 3).
    Words,
    /// Every word in its title (tier 2).
    Title,
    /// A problem phrase is in the query (tier 1b).
    Problem,
    /// The query is its title, or names its field (tier 1a).
    Exact,
}

/// Why a setting is in the results, for the line under it (design 3.7).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Why {
    /// By its own texts: nothing to say.
    Own,
    /// By a problem phrase: the sentence to show under it (a Turkish source; "" when the title says it all).
    Problem(&'static str),
    /// By a word people use for it that its texts do not hold (as it was typed: "görünmüyor", not the folded "gorunmuyor").
    Word(String),
    /// By a name it had before (as it was written).
    OldName(&'static str),
    /// By one of its choices (as it is shown).
    Choice(String),
}

/// One setting found: which [`Doc`], how, and why.
#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub index: usize,
    pub tier: Tier,
    pub why: Why,
    /// The order inside a tier: whole words and starts of words add, typos cost, the interface's language and an off-ish verb on
    /// a switch add.
    inner: i32,
    /// Among equals, the settings people ask about most first (30 down to 1; 0 for the others).
    popular: i32,
    /// Found only through its page's name or blurb: these keep the page's order (issue 4694).
    by_page: bool,
    /// Found by a choice that is the query, not one that only holds its words.
    whole: bool,
}

impl Hit {
    /// A setting listed by a filter chip with no query (M29): nothing matched, so nothing to say and no rank; the list keeps the
    /// pages' order.
    pub(crate) fn listed(index: usize) -> Hit {
        Hit { index, tier: Tier::Exact, why: Why::Own, inner: 0, popular: 0, by_page: true, whole: false }
    }
}

// ---------------------------------------------------------------- the words of a text

/// Folds a word for comparing: case and the Turkish dotless i (`fold_case`), and the marks of Latin letters, so that a Turkish
/// word typed on an English keyboard (ş as s, ğ as g, design 3.3) is the same word; an apostrophe goes ("Dock'u" is "docku",
/// "can't" is "cant") so that a Turkish suffix stays on its word.
pub(crate) fn fold(s: &str) -> String {
    rf_core::entry::fold_case(s)
        .chars()
        .filter_map(|c| match c {
            '\'' | '’' | '‘' | 'ʼ' => None,
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => Some('a'),
            'ç' | 'ć' | 'č' => Some('c'),
            'é' | 'è' | 'ê' | 'ë' | 'ē' => Some('e'),
            'ğ' => Some('g'),
            'í' | 'ì' | 'î' | 'ï' | 'ī' => Some('i'),
            'ñ' => Some('n'),
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' => Some('o'),
            'ş' | 'š' | 'ś' => Some('s'),
            'ú' | 'ù' | 'û' | 'ü' | 'ū' => Some('u'),
            'ý' | 'ÿ' => Some('y'),
            'ž' | 'ź' | 'ż' => Some('z'),
            _ => Some(c),
        })
        .collect()
}

/// What ends a word. `+`, `.`, `-`, `_` and `^` do not: "alt+tab", "win+.", "auto-hide", "dock_autohide" and "^" stay whole.
fn is_sep(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '?' | '!' | ',' | ';' | ':' | '"' | '“' | '”' | '„' | '«' | '»' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '|' | '/' | '\\' | '·' | '›' | '…' | '=' | '*' | '&' | '#' | '~' | '—' | '–'
                | '，' | '。' | '、' | '；' | '：' | '？' | '！' | '（' | '）' | '【' | '】' | '《' | '》' | '「' | '」' | '『' | '』' | '〔' | '〕' | '〈' | '〉' | '～' | '・' | '･' | '゠' | '／' | '｜'
        )
}

/// Whether `c` is a Han, Kana or Hangul character for which settings search allows substring matches within a token.
fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3007
            | 0x3041..=0x309F
            | 0x30A1..=0x30FA
            | 0x30FC..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x2FA1F
            | 0x30000..=0x323AF
    )
}

fn has_cjk(s: &str) -> bool {
    !s.is_ascii() && s.chars().any(is_cjk)
}

/// The words of a text with where each stands in it (for the highlights), folded; a final full stop goes ("opening." is
/// "opening", "win+." keeps its own), and a piece with no letter or digit goes too, but for "^" and a lone "+", which joins.
/// Splits at CJK / non-CJK boundaries so mixed text like "自动隐藏Dock" or "Dockを自動非表示" yields separate tokens.
fn pieces(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    let mut start: Option<(usize, bool)> = None;
    let push = |from: usize, to: usize, out: &mut Vec<(Range<usize>, String)>| {
        let mut w = fold(&text[from..to]);
        while w.len() > 1 && w.ends_with('.') && !w.ends_with("+.") {
            w.pop();
        }
        if w == "^" || w == "+" || w.chars().any(char::is_alphanumeric) {
            out.push((from..to, w));
        }
    };
    for (i, c) in text.char_indices() {
        if is_sep(c) {
            if let Some((s, _)) = start.take() {
                push(s, i, &mut out);
            }
        } else {
            let cjk = is_cjk(c);
            match start {
                Some((s, prev)) if prev != cjk => {
                    push(s, i, &mut out);
                    start = Some((i, cjk));
                }
                None => start = Some((i, cjk)),
                _ => {}
            }
        }
    }
    if let Some((s, _)) = start {
        push(s, text.len(), &mut out);
    }
    out
}

/// The folded words of a text, with "win + r" written as people write it, "win+r" (design 3.2, step 1).
pub(crate) fn tokens(text: &str) -> Vec<String> {
    tokens_at(text).into_iter().map(|(_, w)| w).collect()
}

/// [`tokens`] with where each stands in the text (a joined one from its first part to its last), so that the line under a
/// result can say a word as it was typed, marks and capitals kept.
fn tokens_at(text: &str) -> Vec<(Range<usize>, String)> {
    let mut out: Vec<(Range<usize>, String)> = Vec::new();
    let mut glue = false;
    for (r, w) in pieces(text) {
        if w == "+" {
            glue = !out.is_empty();
            continue;
        }
        match out.last_mut() {
            Some((at, last)) if glue || last.ends_with('+') || w.starts_with('+') => {
                if glue {
                    last.push('+');
                }
                last.push_str(&w);
                at.end = r.end;
            }
            _ => out.push((r, w)),
        }
        glue = false;
    }
    out
}

/// The words a text can be matched by: its tokens, the parts of a joined one ("dock_autohide" also as "dock" and "autohide",
/// "alt+tab" as "alt" and "tab"), and each two neighbours written together ("wallpaper engine" as "wallpaperengine", "auto hide"
/// as "autohide": design 3.3), which only an equal word matches.
#[derive(Debug, Default)]
struct Words {
    list: Vec<String>,
    joined: HashSet<String>,
}

fn words_of(texts: &[&str]) -> Words {
    let mut w = Words::default();
    let mut seen = HashSet::new();
    for text in texts {
        let toks = tokens(text);
        for pair in toks.windows(2) {
            w.joined.insert(format!("{}{}", pair[0], pair[1]));
        }
        for t in toks {
            let parts: Vec<&str> = t.split(['+', '-', '_', '.']).filter(|p| p.chars().any(char::is_alphanumeric)).collect();
            if parts.len() > 1 {
                w.list.extend(parts.iter().map(|p| p.to_string()));
            }
            w.list.push(t);
        }
    }
    // (a word once: the page's words come in four forms, mostly the same)
    w.list.retain(|x| seen.insert(x.clone()));
    w
}

// ---------------------------------------------------------------- the query

/// The verbs of wanting something changed (design 3.2, step 2), the longer first; `true` for the off-ish ones, which rank a
/// setting that can be turned off first among equals (F3b). They never count as a missing word.
const INTENTS: &[(&[&str], bool)] = &[
    (&["get", "rid", "of"], true),
    (&["turn", "off"], true),
    (&["turn", "on"], false),
    (&["switch", "off"], true),
    (&["switch", "on"], false),
    (&["disable"], true),
    (&["enable"], false),
    (&["stop"], true),
    (&["remove"], true),
    (&["hide"], true),
    (&["unhide"], false),
    (&["show"], false),
    (&["change"], false),
    (&["make"], false),
    (&["set"], false),
    (&["use"], false),
    (&["kapat"], true),
    (&["ac"], false),
    (&["gizle"], true),
    (&["goster"], false),
    (&["degistir"], false),
    (&["kaldir"], true),
    (&["durdur"], true),
];

/// The words that say nothing about which setting is meant (design 3.2, step 3; F3a), folded. "rusty files" goes as a pair
/// only: "files" alone is a real word ("hidden files").
const STOP: &[&str] = &[
    "a", "an", "the", "how", "do", "does", "did", "i", "im", "me", "my", "to", "is", "are", "was", "there", "any", "anyway", "way", "can",
    "could", "should", "would", "it", "its", "this", "that", "so", "on", "of", "in", "for", "from", "with", "and", "or", "but", "please",
    "want", "need", "have", "has", "get", "setting", "settings", "option", "options", "feature", "rustyfiles", "nasil", "ben", "bir",
    "var", "mi", "mu", "ayar", "ayari", "ayarlar", "acaba", "lutfen", "icin", "ile", "ve", "bu", "su",
];

#[derive(Debug, Clone, Default)]
struct Query {
    /// Every token, little words too: the whole query, for "the query is the title".
    raw: String,
    /// The words that must match (design 3.2, step 4).
    content: Vec<String>,
    /// The content words as they were typed, one for each of `content` (what the line under a result quotes).
    shown: Vec<String>,
    /// The content words and the intent verbs (a two-word verb as one, "turn off"): what a problem phrase is held against.
    words: Vec<String>,
    /// The intent verbs' own words, which count when the title has them ("show hidden items").
    intent_words: Vec<String>,
    offish: bool,
}

impl Query {
    /// The `i`th content word as it was typed.
    fn typed(&self, i: usize) -> String {
        self.shown.get(i).or(self.content.get(i)).cloned().unwrap_or_default()
    }
}

/// Whether a query is one the search answers (design 3.2, 3.7): two letters or more, and a word that is not a little word or a
/// verb of wanting ("d", "how do i" and "turn off" are not), or one such verb of a single word alone ("hide"). The window shows
/// nothing for the others, neither results nor "no setting matches", and dims no category.
pub(crate) fn is_searchable(query: &str) -> bool {
    !parse(query).content.is_empty() && query.chars().filter(|c| c.is_alphanumeric() || *c == '^').count() >= 2
}

fn parse(q: &str) -> Query {
    let at = tokens_at(q);
    let toks: Vec<String> = at.iter().map(|(_, w)| w.clone()).collect();
    let mut out = Query { raw: toks.join(" "), ..Default::default() };
    // where the last verb stands, for a query that holds nothing else
    let mut verb_at = 0;
    let mut i = 0;
    'next: while i < toks.len() {
        for (verb, off) in INTENTS {
            if toks.len() - i >= verb.len() && verb.iter().zip(&toks[i..]).all(|(v, t)| v == t) {
                out.words.push(verb.join(" "));
                out.intent_words.extend(verb.iter().map(|v| v.to_string()));
                out.offish |= off;
                verb_at = i;
                i += verb.len();
                continue 'next;
            }
        }
        if toks[i] == "rusty" && toks.get(i + 1).is_some_and(|n| n == "files") {
            i += 2;
            continue;
        }
        if !STOP.contains(&toks[i].as_str()) {
            // (a final full stop is no part of the word, as in `pieces`)
            let typed = &q[at[i].0.clone()];
            out.shown.push(if toks[i].ends_with('.') { typed } else { typed.trim_end_matches('.') }.to_string());
            out.content.push(toks[i].clone());
            out.words.push(toks[i].clone());
        }
        i += 1;
    }
    // ("hide" and nothing else: the verb is the word that is meant)
    if out.content.is_empty() && out.intent_words.len() == 1 {
        out.shown.push(q[at[verb_at].0.clone()].trim_end_matches('.').to_string());
        out.content.append(&mut out.intent_words);
    }
    out
}

// ---------------------------------------------------------------- one word against another

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Typo,
    Contains,
    Prefix,
    Exact,
}

/// How many letters a word may have wrong (design 3.3): none below 5 letters ("dock" must not be "lock"), 1 up to 8, then 2.
fn typo_limit(w: &str) -> usize {
    match w.chars().count() {
        0..=4 => 0,
        5..=8 => 1,
        _ => 2,
    }
}

/// The Damerau–Levenshtein distance (optimal string alignment) between two words, in letters.
fn distance(a: &str, b: &str) -> usize {
    distance_within(a, b, usize::MAX)
}

/// [`distance`], given up (anything above `limit`) as soon as a row has nothing within `limit`: every keystroke compares the
/// query's words with every word of every setting.
fn distance_within(a: &str, b: &str, limit: usize) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let w = b.len() + 1;
    let (mut two, mut one, mut row): (Vec<usize>, Vec<usize>, Vec<usize>) = (vec![0; w], (0..w).collect(), vec![0; w]);
    for i in 1..=a.len() {
        row[0] = i;
        for j in 1..w {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            row[j] = (one[j] + 1).min(row[j - 1] + 1).min(one[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                row[j] = row[j].min(two[j - 2] + 1);
            }
        }
        if row.iter().min().is_some_and(|&m| m > limit) {
            return limit.saturating_add(1);
        }
        std::mem::swap(&mut two, &mut one);
        std::mem::swap(&mut one, &mut row);
    }
    one[b.len()]
}

/// How a query word `w` matches a text word `x`: equal, the start of it (from 2 letters), a substring for CJK scripts that
/// write without spaces, or within the typo limit for alphabetic words.
fn kind(w: &str, x: &str) -> Option<Kind> {
    if w == x {
        return Some(Kind::Exact);
    }
    if has_cjk(w) {
        if x.starts_with(w) {
            return Some(Kind::Prefix);
        }
        return x.contains(w).then_some(Kind::Contains);
    }
    if w.chars().count() >= 2 && x.starts_with(w) {
        return Some(Kind::Prefix);
    }
    let limit = typo_limit(w);
    (limit > 0 && w.chars().count().abs_diff(x.chars().count()) <= limit && distance_within(w, x, limit) <= limit).then_some(Kind::Typo)
}

/// The best match of `w` among a text's words.
fn best_in(w: &str, words: &Words) -> Option<Kind> {
    if words.joined.contains(w) {
        return Some(Kind::Exact);
    }
    let mut best = None;
    for x in &words.list {
        match kind(w, x) {
            Some(Kind::Exact) => return Some(Kind::Exact),
            k => best = best.max(k),
        }
    }
    best
}

/// What a matched word adds inside its tier: an equal word more than the start of one, a typo costs 40 (design 3.2).
fn bonus(k: Kind) -> i32 {
    match k {
        Kind::Exact => 20,
        Kind::Prefix => 10,
        Kind::Contains => 5,
        Kind::Typo => -40,
    }
}

// ---------------------------------------------------------------- what people call a setting (design 3.4 to 3.6)

/// The words people use for a setting when they ask for it (Discord and GitHub, December 2026; design 3.4) that its title and
/// description do not hold, in English, Turkish and Russian: the search finds the setting by them in every interface language.
/// Keyed by the setting's title (its Turkish source, as the pages draw it today); a test checks that every title still exists.
/// The first 33 lines are the search words of origin/main, all kept.
pub(crate) const WORDS: &[(&str, &str)] = &[
    ("Güncelleme kanalı", "update channel stable canary nightly beta test builds prerelease güncelleme kanal beta test experimental updates test version new beta test sürümü"),
    ("Pencere arka planı", "glass transparent see-through blur acrylic mica solid screenshot screen sharing cam şeffaf saydam bulanık ekran görüntüsü paylaşım hyperglass liquid glass transparency opacity not transparent opaque obs record recording screen share discord call stream capture black invisible snip kayıt yayın görünmüyor siyah стекло прозрачный размытие акрил слюда непрозрачный скриншот демонстрация экрана"),
    ("Menü arka planı", "glass transparent blur right-click context menu cam şeffaf saydam sağ tık acrylic mica transparency стекло прозрачный размытие контекстное меню правая кнопка"),
    ("Düz Dock (camsız)", "glass transparent see-through blur opaque taskbar screenshot screen sharing cam şeffaf saydam bulanık görev çubuğu ekran görüntüsü hyperglass transparency opacity not transparent obs record recording stream capture invisible black стекло прозрачный размытие непрозрачный панель задач скриншот демонстрация экрана убрать прозрачность"),
    ("Simge büyütme", "zoom magnify hover grow bigger animation icons taskbar yakınlaştır büyüt büyüme hover animasyon simge görev çubuğu growing enlarge expand pop up fixed size same size no animation keep it small sabit boyut küçük kalsın увеличение значков значки иконки растут при наведении ховер анимация док панель задач"),
    ("Pencere büyütülünce Dock küçülsün", "zoom grow hover bigger smaller shrink taskbar animation maximized büyüme küçülme görev çubuğu animasyon growing fixed size same size keep it small док растет уменьшается тонкий развернутое окно на весь экран"),
    ("Windows görev çubuğu hiç kayarak çıkmasın", "taskbar slides pops up auto-hide autohide windows taskbar shows görev çubuğu otomatik gizle çıkıyor beliriyor disappear kayboluyor панель задач всплывает показывается автоскрытие скрыть совсем"),
    ("Dock'u otomatik gizle", "taskbar auto-hide autohide hide görev çubuğu otomatik gizle sakla auto hide disappear hide when maximized kayboluyor док автоскрытие скрывать панель задач прячется"),
    ("Dock boyutu", "size bigger smaller icons tray scale boyut büyük küçük simge tepsi размер дока больше меньше значки масштаб панель задач"),
    ("Tepsi simgeleri sık dursun", "tray icons spacing system tray notification area tepsi simge aralık bildirim alanı трей значки тесно область уведомлений системный трей расстояние"),
    ("Görev Yöneticisi olarak açılacak program", "task manager taskmgr process explorer görev yöneticisi"),
    ("Windows Görev Yöneticisi yerine HyperTask'ı aç", "task manager taskmgr ctrl shift esc görev yöneticisi диспетчер задач процессы"),
    ("Ctrl+Shift+Esc HyperTask'i açsın", "task manager taskmgr ctrl shift esc shortcut keyboard görev yöneticisi kısayol tuş диспетчер задач горячие клавиши сочетание"),
    ("Klasör boyutlarını hesapla", "folder size sizes size column klasör boyutu boyut sütunu размер папок сколько весит папка столбец размер"),
    ("Küçük resimleri göster", "thumbnails previews pictures images önizleme resim görsel миниатюры превью картинки изображения фото эскизы"),
    ("Boşluk şunu açsın", "space spacebar preview quick look quicklook seer boşluk tuşu önizleme пробел предпросмотр быстрый просмотр"),
    ("Tüm komutları göster", "right-click context menu missing commands shift create shortcut sağ tık eksik komut kısayol oluştur old context menu show more options long menu git bash here eski sağ tık контекстное меню правая кнопка нет пунктов отсутствуют команды создать ярлык"),
    ("Animasyonlar", "animation motion effects reduce animasyon hareket efekt disable animations reduce motion performance mode low-end turn off effects animasyonları kapat анимации движение эффекты отключить уменьшить"),
    ("Hızlı dosya işlemleri", "copy move speed slow stuck engine kopyala taşı hız yavaş takılıyor motor копирование перемещение скорость медленно зависло движок"),
    ("Başka programlardan açılan klasörler şurada açılsın", "new tab new window separate windows open folder tabs explorer win+e double click desktop yeni sekme yeni pencere ayrı pencere klasör aç sekmeler masaüstü disable tabs no tabs virtual desktop open in new window sekmesiz новая вкладка новое окно отдельные окна папка открывается браузер рабочий стол двойной щелчок"),
    ("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın", "default file explorer win+e replace explorer open folders varsayılan dosya gezgini explorer yerine default explorer instead of explorer hijack file explorer opens win+r disable file explorer explorer.exe varsayılan dosya yöneticisi файловый менеджер по умолчанию проводник заменить"),
    ("Explorer pencereleri rustyfiles'a taşınsın", "file explorer windows replace explorer catch dosya gezgini explorer yerine open folders file explorer opens проводник окна папок перехватывать заменить"),
    ("Windows kabuğu olarak rustyfiles (deneysel)", "shell explorer.exe replace explorer desktop taskbar start menu kabuk masaüstü görev çubuğu başlat оболочка заменить проводник рабочий стол панель задач пуск"),
    ("Pencere kapatılınca arka planda çalışmaya devam et", "background tray fast start win+e speed arka plan tepsi hızlı açılış фон трей быстрый запуск скорость закрыл окно работает"),
    ("Windows başladığında rustyfiles'ı aç", "startup autostart boot sign in başlangıç otomatik başlat açılış автозапуск загрузка вход в систему старт"),
    ("Oturum açıldığında rustyfiles'ı aç", "startup autostart boot sign in login başlangıç otomatik başlat açılış"),
    ("Güncellemeden sonra yenilikleri göster", "whats new changelog release notes update tab page yenilikler sürüm notları güncelleme sekme"),
    ("Masaüstüne kar yağsın", "snow falling desktop wallpaper new year christmas winter flakes kar masaüstü yılbaşı снег рабочий стол новый год снежинки"),
    ("Kar tanesi sayısı", "snow flakes amount density many thick kar yoğunluk снег снежинки количество густота плотность"),
    ("Kar tanesi boyutu", "snow flake size big small kar büyüklük снег размер снежинок крупные мелкие"),
    ("Düşme hızı", "snow falling speed fast slow kar hız снег скорость падения быстро медленно"),
    ("Yana salınım", "snow sway wind sideways drift kar rüzgar снег ветер качание вбок"),
    ("Ses simgesine sağ tık menüyü açsın", "sound volume right click menu output devices speakers mixer ses sağ tık menü çıkış aygıtı hoparlör karıştırıcı звук громкость правая кнопка меню устройства вывода динамики микшер"),
    ("Yeniden başlat ve kapat sormadan çalışsın", "shutdown power confirm confirmation restart yeniden başlat kapat onay выключение перезагрузка подтверждение спрашивает питание"),
    // (design 3.4, step M11: the rows that were not in the search words before)
    ("Cam, arkasındakine uysun", "glass transparent transparency blur cam şeffaf"),
    ("Dock saydamlığı", "glass transparent transparency see-through opacity cam şeffaf saydam"),
    ("İşaretçi üzerindeyken küçük kalsın", "grow growing bigger zoom hover keep it small büyüme küçük kalsın"),
    ("Daralsın da", "grow growing bigger zoom shrink keep it small büyüme küçük kalsın"),
    ("Orta ada yan adalar kadar alçak olsun", "grow growing bigger zoom low keep it small büyüme küçük kalsın"),
    ("Güncellemeleri kendiliğinden denetle ve indir", "never check stop update notifications updates güncelleme denetleme"),
    ("HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)", "media pop up popup dynamic island notch music island now playing pill island volume popup osd medya ada ses penceresi"),
    ("rustyfiles nasıl çalışsın", "default file manager default explorer replace explorer instead of explorer hijack win+e win+r open folders use explorer again disable file explorer give explorer back explorer.exe varsayılan dosya yöneticisi dosya gezgini explorer yerine gezgini geri getir"),
    ("Dock için ekranda yer ayır", "windows under the dock reserve room space maximized one bar"),
    ("Dock tarzı", "one bar merged fused unify islands single bar solid taskbar like windows taskbar everything together tek çubuk birleşik"),
    ("Görev çubuğu düzeni", "center centre centered middle windows 11 style like win11 start in the middle search in the middle align ortala ortada windows 11 gibi apps left like windows 10 taskbar layout"),
    ("rustyfiles Başlat menüsünü kullan", "start11 open-shell startallback other start menu windows start menu windows key win key lmeta two start menus başlat menüsü windows tuşu iki başlat"),
    ("Tüm tepsi simgeleri adada (^ paneli olmadan)", "tray system tray notification area hidden icons overflow ^ chevron pin tray icon eartrumpet show all tray icons tepsi bildirim alanı gizli simgeler"),
    ("Tepsi iki satırda", "tray system tray notification area tepsi трей два ряда значки область уведомлений"),
    ("rustyfiles Dock'unu kullan", "tray system tray taskbar görev çubuğu tepsi"),
    // (design 3.4, M28: the parts' own switches)
    ("Alt+Tab rustyfiles'ın pencere değiştiricisini açsın", "alt tab alt+tab switcher task switcher window switcher win+tab panels so small windows' own alt+tab pencere değiştirici"),
    ("Windows tuşu rustyfiles Başlat'ını açsın", "start11 open-shell startallback other start menu windows start menu windows key win key lmeta two start menus win+d win+r başlat menüsü windows tuşu iki başlat"),
    ("Programların tepsi simgeleri Dock'ta", "tray system tray notification area hidden icons tray icons tepsi bildirim alanı gizli simgeler"),
    ("Dock çalışırken Windows görev çubuğunu gizle", "taskbar windows taskbar shows two bars hide taskbar görev çubuğu görev çubuğunu gizle"),
    ("Ses ve medya tuşları rustyfiles'ın açılır penceresini göstersin", "volume keys media keys volume pop up osd ses tuşları medya tuşları"),
    ("Windows'un ses penceresi açılmasın", "volume pop up volume popup osd hide windows volume volume flyout volume bar hidevolumeosd ses penceresi ses göstergesi gizle"),
    ("Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)", "wallpaper engine lively live wallpaper animated wallpaper interactive wallpaper gif wallpaper rainmeter duplicate icons double icons black desktop fences stardock hareketli duvar kâğıdı çift simge siyah masaüstü"),
    ("rustyfiles masaüstü (duvar kâğıdı ve simgeler)", "duplicate icons double icons black desktop fences çift simge siyah masaüstü"),
    ("Her zaman klasik Windows menüsü", "old context menu classic menu win11 menu windows 10 menu show more options nanazip eski sağ tık klasik menü"),
    ("Yılbaşı süsleri", "christmas xmas snow dust decorations festive holiday sparkles christmas dock frost yılbaşı kar süs buz"),
    ("DirectLook: Boşlukla önizleme", "space spacebar quick look quicklook preview peek seer boşluk tuşu önizleme"),
    ("Bildirim alanında DirectLook simgesi", "tray system tray notification area directlook icon hidden icons tepsi bildirim alanı трей значок область уведомлений"),
    ("Ayarları dışa aktar", "export import backup back up sync settings new pc laptop transfer settings settings.toml copy my setup yedekle dışa aktar içe aktar"),
    ("Ayarları içe aktar", "import backup restore new pc laptop transfer settings settings.toml copy my setup yedekle içe aktar"),
    ("Tüm ayarları varsayılanlara döndür", "reset factory defaults start over restore sıfırla"),
    ("Sürücü alanı sayıyla", "free space disk space storage left remaining space total space how full boş alan disk alanı"),
    ("Boş alanı göster", "free space disk space remaining space boş alan"),
    ("Klasör ağacı", "drives missing drives section this pc tree view collapsible folders chevrons storage sürücüler yok"),
    ("Dock'u her ekranda göster", "second monitor other screen one monitor only multi monitor multiple displays every screen ikinci ekran çoklu monitör"),
    ("Listeden açılan klasörler yeni sekmede açılsın", "new tab new window open in new window yeni sekme"),
    ("Her klasörde aynı düzen ve sıralama", "column order same columns everywhere global columns every folder same view make default for all folders column width her klasör aynı sütun sırası"),
    ("Windows'un adlarda izin vermediği karakterleri düzelt", "dot at the end trailing dot trailing space dot disappears spaces before extension sondaki nokta"),
    ("Arşivleri klasör gibi aç", "winrar 7-zip open zip in archive program zip opens inside arşiv programı"),
    ("Disk kalıplarını çift tıklayınca bağla", "iso img vhd vhdx mount drive disc disk image bağla sürücü"),
    ("Ad çakışmasını pencerenin ortasında sor", "overwrite replace skip keep both prompt popup dialog conflict already exists same name üzerine yaz değiştir atla aynı ad"),
    ("İlerleme nerede görünsün", "status center copy progress progress popup too small progress window kopyalama ilerlemesi"),
    ("Önizleme kapanma gecikmesi", "hover preview close delay grace timeout linger disappear önizleme kapanma gecikme süre"),
    ("Önizlemede orta tıkla pencereyi kapat", "middle click wheel click close window mouse wheel close orta tık"),
    ("Masaüstünü göster şeridi", "show desktop win+d peek aero peek desktop button masaüstünü göster"),
    ("Küçültülen pencereler Dock'a doğru uçsun", "minimize animation genie fly minimise effect küçültme animasyonu"),
    ("Saatte saniyeleri göster", "clock time seconds 12-hour 24-hour saat saniye"),
    ("Saatin altında tarih", "clock time date hide date hide clock saat tarih"),
    ("Win+V ile rustyfiles pano geçmişini aç", "clipboard win+v paste history pano geçmişi"),
    ("Win+. ile rustyfiles emoji panelini aç", "emoji win+. win+; kaomoji"),
    ("Hızlıyken gerçek imleci gizle", "pointer disappears cursor gone trail mouse blur imleç kayboluyor"),
    ("Windows'un kendi uygulamaları klasörü değil, yalnızca dosyayı açsın", "trusted source unblock photos warning photos previous next güvenilir kaynak"),
    ("Klasörde yazınca", "type to search live filter find as you type quick find yazarak arama"),
    ("Ayarlar, Geri Dönüşüm Kutusu ve hyperdownload yeni sekmede açılsın", "settings in new tab keep my folder tab ayarlar yeni sekmede"),
    ("Çizim", "high cpu gpu slow lag performance yüksek cpu yavaş"),
    ("Total Commander tuşları", "total commander f5 copy f6 move orthodox"),
    // (design 3.4, M24: the Alt+Tab page's rows lost "Alt+Tab" from their titles; the page's words are theirs too)
    ("Kartı fare seçsin", "alt tab alt+tab switcher task switcher window switcher pencere değiştirici"),
    ("Değiştiricinin arkasında cam", "alt tab alt+tab switcher task switcher window switcher pencere değiştirici glass transparent cam стекло прозрачный жидкое стекло убрать прозрачность сплошной фон переключатель окон"),
    // (issue 3546: the same words in Russian, for a Russian interface or a Russian question)
    ("Öğeleri tek tıklamayla aç", "один клик двойной щелчок открывать папки одним кликом нажатием сразу главная быстрый доступ плитки"),
    ("Dosya uzantılarını göster", "расширения файлов показывать скрывать тип файла"),
    ("Önizleme paneli", "предпросмотр панель справа превью"),
    ("Tema", "тема оформление цвета темная светлая"),
    ("Yazı tipi", "шрифт размер текста"),
    ("Akıcı kaydırma", "плавная прокрутка скролл мышь колесо"),
    ("Kaydırma çubuğu hep görünsün", "полоса прокрутки скроллбар всегда показывать"),
    ("Simge boyutu", "размер значков иконок крупные мелкие"),
];

/// The names a setting had before (design 3.6), as people and our own answers still write them: they find it, and the result
/// says "Renamed from …" (for two versions after a rename, 4.14). A name the setting still has is no news and is not said.
const OLD_NAMES: &[(&str, &[&str])] = &[
    ("Güncelleme kanalı", &["Take beta versions too"]),
    ("Programların tepsi simgeleri Dock'ta", &["Let rustyfiles collect tray icons too"]),
    ("Alt+Tab rustyfiles'ın pencere değiştiricisini açsın", &["Alt+Tab opens rustyfiles' window switcher (experimental)"]),
    ("Explorer pencereleri rustyfiles'a taşınsın", &["Catch Explorer windows", "Explorer windows other programs open", "Folder windows opened in File Explorer", "Explorer'da açılan klasör pencereleri"]),
    ("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın", &["Make rustyfiles the default file manager", "Default file manager (experimental)", "Folders and Win+E open in rustyfiles", "Set as default file manager", "Varsayılan dosya yöneticisi olarak ayarla"]),
    ("Win+V ile rustyfiles pano geçmişini aç", &["Own clipboard history (experimental)"]),
    ("rustyfiles masaüstü (duvar kâğıdı ve simgeler)", &["Use Windows' own desktop", "Windows'un kendi masaüstünü kullan"]),
    ("Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)", &["Live wallpaper apps", "Canlı duvar kâğıdı uygulamaları"]),
    ("Düz Dock (camsız)", &["Solid background", "Düz arka plan"]),
    ("Pencere arka planı", &["Background material", "Arka plan malzemesi"]),
    ("Menü arka planı", &["Popup menu material", "Açılır menü malzemesi"]),
    ("Pencere büyütülünce Dock küçülsün", &["Make the dock thin when a window is maximized", "Pencere büyütüldüğünde dock'u incelt"]),
    ("Dock için ekranda yer ayır", &["Keep windows from going under the dock", "Pencereler dock'un altına girmesin"]),
    ("Windows görev çubuğu hiç kayarak çıkmasın", &["Keep the Windows taskbar fully hidden", "Windows görev çubuğu tamamen gizli kalsın"]),
    // (the two switches that fought are one choice since M27, design 4.7)
    ("Görev çubuğu düzeni", &["Apps on the left", "Start and search in the middle", "Uygulamalar solda", "Başlat ve arama ortada"]),
    ("Simge üzerinde kaydırmak şunu değiştirsin", &["Scroll over an icon to change the app's volume", "Scroll over an icon to change the overall volume", "Simge üzerinde kaydırarak uygulamanın sesini ayarla", "Simge üzerinde kaydırarak sistemin sesini ayarla"]),
    ("Dock'un yeri", &["Dock on the right edge", "Dock sağ kenarda", "Dock at the top", "Dock on the left", "Dock solda", "Dock üstte"]),
    ("Tepsi simgeleri sık dursun", &["Compact tray", "Sıkışık tepsi"]),
    ("Başka programlardan açılan klasörler şurada açılsın", &["Folders opened from elsewhere", "Başka yerden açılan klasörler"]),
    ("Windows'un adlarda izin vermediği karakterleri düzelt", &["Correct characters names cannot have", "Adlardaki geçersiz karakterleri düzelt"]),
    ("Çizim", &["Rendering mode", "Çizim yöntemi"]),
    ("DirectLook: Boşlukla önizleme", &["Use DirectLook", "DirectLook'u kullan"]),
    ("Boşluk şunu açsın", &["Space opens QuickLook", "Space opens Seer", "Boşluk QuickLook'u açsın", "Boşluk Seer'i açsın"]),
    ("Tab ile gezinme", &["Tab moves between the tabs, the sidebar and the panes", "Tab ile sekmeler, kenar çubuğu ve paneller arasında dolaş"]),
    ("Dar kenar çubuğu (yalnızca simgeler)", &["Sidebar icon rail", "Kenar çubuğu simge şeridi"]),
    ("Resmin belirginliği", &["Visibility", "Görünürlük"]),
    // (design 2.3, M24: the names the settings had before their labels said what they do)
    ("Windows Dosya Gezgini gibi görünsün", &["Windows File Explorer look", "Windows Dosya Gezgini görünümü"]),
    ("Dosya Gezgini'nin boyutları ve aralıkları", &["File Explorer's measures", "Dosya Gezgini'nin ölçüleri"]),
    ("Windows'un simgeleri: kenar çubuğunda ve sekmelerde", &["Windows icons in the sidebar and on tabs", "Kenar çubuğunda ve sekmelerde Windows simgeleri"]),
    ("Windows'un simgeleri: araç çubuğunda", &["Windows icons", "Windows simgeleri"]),
    ("Windows'un simgeleri: menülerde", &["Windows icons in menus", "Menülerde Windows simgeleri"]),
    ("Araç çubuğu Ana Sayfa'da da kalsın", &["Keep the command bar on Home", "Komut çubuğu Ana Sayfa'da da dursun"]),
    ("Araç çubuğunun yüksekliği", &["Command bar height", "Komut çubuğunun yüksekliği"]),
    ("Sürücü alanı sayıyla", &["Show drive space in numbers", "Sürücülerin doluluğunu sayıyla göster"]),
    ("Cam, arkasındakine uysun", &["Glass follows what is behind it", "Cam, arkasındakine göre açılıp koyulaşsın"]),
    ("Dock performans kipi", &["Performance mode", "Performans kipi"]),
    ("Küçültülen pencereler Dock'a doğru uçsun", &["Minimized windows fly toward the taskbar", "Küçültülen pencereler görev çubuğuna doğru uçsun"]),
    ("Tek çubuğun görünüşü", &["Dock backdrop when maximized", "Büyütülmüş pencerede dock arka planı"]),
    ("Pencere büyükken çubuk düz olsun", &["The bar turns opaque for maximized windows", "Büyütülmüş pencerede çubuk opak olsun"]),
    ("İşaretçi üzerindeyken küçük kalsın", &["Keep the dock thin under the pointer", "İşaretçi üzerindeyken ince kalsın"]),
    ("Daralsın da", &["Compact thin Dock when a window is maximized", "Pencere büyütüldüğünde ince Dock'u daralt"]),
    ("Yaylı animasyonlar", &["Lively animations", "Canlı animasyonlar"]),
    ("Yazı rengi", &["The Dock's text color", "Dock'un yazı rengi"]),
    ("Dock'ta arama", &["Search"]),
    ("HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)", &["HyperIsland (experimental)", "HyperIsland (deneysel)"]),
    ("HyperIsland'da Caps Lock ve Num Lock", &["Lock keys in HyperIsland", "HyperIsland'da kilit tuşları"]),
    ("Dock'ta Görev Yöneticisi", &["Show Task Manager in the Dock", "Görev Yöneticisi'ni dock'ta göster"]),
    ("Tüm tepsi simgeleri adada (^ paneli olmadan)", &["All tray icons on the island", "Tepsi simgelerinin tümü adada"]),
    ("Saatin altında tarih", &["Leave the date out of the clock", "Saatin altında tarihi gösterme"]),
    ("Klavye dili değişince göster", &["Show the language when it changes", "Dil değişince göster"]),
    ("Kartı fare seçsin", &["Alt+Tab: the mouse chooses a card", "Alt+Tab'da fare kartı seçsin"]),
    ("Değiştiricinin arkasında cam", &["Alt+Tab: glass background", "Alt+Tab'da cam arka plan"]),
    ("Diğer programların simge rozetleri", &["Show other programs' icon overlays", "Diğer programların simge işaretlerini göster"]),
    ("Korunan işletim sistemi dosyaları da", &["Show protected operating system files", "Korunan işletim sistemi dosyalarını göster"]),
    ("Liste düzeninde de", &["Show thumbnails in the List layout too", "Liste düzeninde de küçük resim göster"]),
    ("Yeni klasörlerin düzeni", &["Default layout", "Varsayılan düzen"]),
    ("Satır boyutu (Ayrıntılar)", &["Default row size", "Varsayılan satır boyutu"]),
    ("Simge boyutu (Izgara)", &["Default icon size", "Varsayılan simge boyutu"]),
    ("Her klasörde aynı düzen ve sıralama", &["Use the same layout and sorting in all folders", "Düzen ve sıralamayı tüm klasörlerde eşitle"]),
    ("Satırın boş yerinden sürükleyince seçim kutusu çizilsin", &["Start a selection box from a row's empty space", "Satırın boş yerinden seçim kutusu başlat"]),
    ("Silmeden önce sor", &["Confirm before deleting", "Silmeden önce onay iste"]),
    ("İlerleme nerede görünsün", &["Transfer progress", "Aktarım ilerlemesi"]),
    ("Listeden açılan klasörler yeni sekmede açılsın", &["Open folders in a new tab", "Klasörleri yeni sekmede aç"]),
    ("Bölmeler", &["Dual pane orientation", "Çift bölme yönü"]),
    ("Sekme başlığında iki klasör", &["Dual pane: both panes' folders on the tab", "Çift bölmede sekmede iki bölmenin klasörü"]),
    ("Sekmenin üzerine gelince öbür bölmenin klasörü", &["Other pane's folder when pointing at a dual-pane tab", "Çift bölmeli sekmenin üzerine gelince öbür bölmenin klasörü"]),
    ("Tüm komutları göster", &["Always show every command in the right-click menu", "Sağ tık menüsünde her zaman tüm komutlar"]),
    ("Çift tıklama resimleri DirectLook'ta açsın", &["Open pictures in DirectLook", "Resimleri DirectLook'ta aç"]),
    ("Gösterilen dosya ve klasör sayısı", &["File and folder result limit", "Dosya ve klasör sonuç sınırı"]),
    ("rustyfiles'ın ad dizini (hızlı)", &["Fast search index", "Hızlı arama dizini"]),
    ("Windows Arama dizini (dosya içerikleri, kind:, size:)", &["Use the Windows Search index", "Aramada Windows dizinini kullan"]),
    ("Güncellemeleri kendiliğinden denetle ve indir", &["Download updates automatically", "Güncellemeleri kendiliğinden indir"]),
    ("Kod düzenleyici (“Düzenleyicide aç”)", &["Editor", "Düzenleyici"]),
    ("Tepsi simgesini gizle", &["Hide system tray icon"]),
    ("Dock'ta süs olmasın", &["No decorations on the Dock"]),
    ("Uygulamaların düğmelerine koyduğu rozetler", &["Show the badges apps put on their taskbar buttons"]),
];

/// Symptoms as people report them, and the setting that answers each (design 3.5): when every word of a phrase is in the query,
/// whatever else it holds, the setting comes first with the sentence under it. Built from the support history: "How to disable
/// media pop up?" holds "media pop up". The sentences are Turkish sources with their English in `i18n_en.rs`.
///
/// Keyed by today's titles (since M28 the Alt+Tab ones and "two start menus" point at the parts' own switches, as the design
/// has them). "columns come back" names Layout and sorting's first row since M17 made it. "auto hide", "free
/// space", "cam" and "dock bigger" are added for the golden queries of 3.9 that the words alone ranked below a title match or a
/// more asked setting.
const PHRASES: &[(&str, &[&str], &str)] = &[
    ("Pencere arka planı", &["black in screenshot", "invisible in obs", "not in screen share", "friend can't see my dock", "can't record", "cam"], "HyperGlass ekran görüntülerine ve kayıtlara girmez: başka bir malzeme seçin, örneğin Düz."),
    ("Düz Dock (camsız)", &["glass dock", "glass effect dock", "dock transparent"], "Düz Dock, Dock'un camını kapatır."),
    ("Windows görev çubuğu hiç kayarak çıkmasın", &["taskbar slides up", "taskbar pops up", "windows taskbar shows over the dock", "görev çubuğu çıkıyor"], "Windows'un kendi görev çubuğunun yukarı kaymasını önler."),
    ("Pencere büyütülünce Dock küçülsün", &["icons still grow", "dock grows with magnification off", "zero growth", "fixed size dock"], "Dock, bir pencere büyütülmüşken inceldiği boyuttan yeniden büyür."),
    ("Simge büyütme", &["animations magnify", "animation dock", "no magnify"], "Animasyonlar ayarı yalnızca yumuşak geçişleri kaldırır; büyümeyi durdurmak için burada Kapalı'yı seçin."),
    ("Dock için ekranda yer ayır", &["one bar does not work", "one bar not working", "islands come back"], "Tek çubuk için “Dock için ekranda yer ayır” açık olmalı; otomatik gizleme açık kalabilir."),
    ("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın", &["folders open in explorer", "explorer opens instead", "win+e opens this pc", "replace file explorer", "default manager", "default file manager", "disable file explorer"], "Klasörler ve Win+E rustyfiles'ta açılır."),
    ("rustyfiles nasıl çalışsın", &["i want file explorer back", "disable rustyfiles explorer", "use the default explorer", "explorer back"], "“Explorer'ın yanında” seçeneğini seçin."),
    ("Windows başladığında rustyfiles'ı aç", &["stop opening", "opens when windows starts", "starts with windows"], "“Windows başladığında rustyfiles'ı aç” ayarını kapatın."),
    ("Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)", &["wallpaper engine not working", "duplicate desktop icons", "black desktop"], ""),
    ("Windows tuşu rustyfiles Başlat'ını açsın", &["two start menus", "windows start menu opens"], ""),
    ("Alt+Tab rustyfiles'ın pencere değiştiricisini açsın", &["disable alt tab", "alt tab small", "turn off rustyfiles alt tab"], "Kapalıyken Windows'un kendi Alt+Tab'ı gelir; Dock çalışmaya devam eder."),
    ("HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)", &["media pop up", "volume pop up", "media popup"], ""),
    ("Tüm tepsi simgeleri adada (^ paneli olmadan)", &["tray icons hidden", "icons in ^", "not hidden in the ^"], ""),
    ("Güncelleme kanalı", &["stayed on the beta", "switching to stable"], "Kararlı'ya dönünce, bir sonraki kararlı sürüm çıkana kadar şimdiki kanalın güncellemeleri gelmeye devam eder."),
    ("Klasör ağacı", &["drives section missing"], "Klasör ağacı açıkken sürücüler ağacın içindedir."),
    ("Düzenini değiştirdiğiniz klasörler kendi düzenini korur", &["columns come back", "folders first does nothing", "layout resets"], "Düzenini değiştirdiğiniz klasörler kendi düzenini korur."),
    ("Hızlıyken gerçek imleci gizle", &["pointer disappears"], ""),
    ("Windows'un kendi uygulamaları klasörü değil, yalnızca dosyayı açsın", &["photos asks trusted source"], ""),
    ("Arşivleri klasör gibi aç", &["zip opens inside rustyfiles"], ""),
    ("Tüm komutları göster", &["create shortcut missing"], "Seyrek kullanılan komutlar Shift+sağ tıkla gelir."),
    ("Her zaman klasik Windows menüsü", &["win11 context menu", "windows 11 menu"], "Windows 11'in kendi menüsü sunulmaz: rustyfiles'ın menüsü ya da klasik menü açılır."),
    ("Çizim", &["high cpu"], ""),
    ("Windows'un adlarda izin vermediği karakterleri düzelt", &["dot disappears at the end"], ""),
    ("Dock'u otomatik gizle", &["auto hide"], ""),
    // (design 3.5, M33)
    ("Win+Shift+S diğer programlara kalsın", &["win shift s taken", "ctrl shift s taken"], "Win+Shift+S yalnızca rustyfiles Windows kabuğuyken onundur; bu anahtar onu başka programlara bırakır."),
    ("Win+V diğer programlara kalsın", &["win v taken"], ""),
    // (the key alone asks for what Win+V does, not for leaving it: "Leave Win+V…" has the shorter title and came first, M33)
    ("Win+V ile rustyfiles pano geçmişini aç", &["win+v"], ""),
    ("Sürücü alanı sayıyla", &["free space"], ""),
    ("Dock boyutu", &["dock bigger", "dock smaller"], ""),
    // (issue 3546: in Russian the words alone tie with the flat Dock, which is the more asked setting and came first)
    ("Değiştiricinin arkasında cam", &["убрать стекло"], ""),
];

/// The settings people ask about most (faq-discord section 1, in its order): among equals, the first gets 30 points, the last 1.
const POPULAR: &[&str] = &[
    "rustyfiles nasıl çalışsın",
    "Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın",
    "Pencere arka planı",
    "Düz Dock (camsız)",
    "Simge büyütme",
    "Pencere büyütülünce Dock küçülsün",
    "Güncelleme kanalı",
    "Dock'u otomatik gizle",
    "Windows görev çubuğu hiç kayarak çıkmasın",
    "Dock için ekranda yer ayır",
    "HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)",
    "rustyfiles Dock'unu kullan",
    "Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)",
    "Tüm komutları göster",
    "Tüm tepsi simgeleri adada (^ paneli olmadan)",
    "Görev çubuğu düzeni",
    "rustyfiles Başlat menüsünü kullan",
    "Başka programlardan açılan klasörler şurada açılsın",
    "DirectLook: Boşlukla önizleme",
    "Dock'u her ekranda göster",
    "Yılbaşı süsleri",
    "Ayarları dışa aktar",
    "Sürücü alanı sayıyla",
    "Klasör ağacı",
    "Windows başladığında rustyfiles'ı aç",
    "Menü arka planı",
    "Dock boyutu",
    "Animasyonlar",
    "Explorer pencereleri rustyfiles'a taşınsın",
    // (before the thumbnail cache, whose title is shorter)
    "Küçük resimleri göster",
];

/// The tables' titles, fields and switches by the title as drawn now (in whatever language is active).
struct Known {
    key: HashMap<String, &'static str>,
    fields: HashMap<String, Vec<&'static str>>,
    switches: HashSet<String>,
}

impl Known {
    fn new() -> Self {
        let t = crate::i18n::t;
        let mut key = HashMap::new();
        let titles = WORDS.iter().map(|w| w.0).chain(OLD_NAMES.iter().map(|o| o.0)).chain(PHRASES.iter().map(|p| p.0)).chain(POPULAR.iter().copied());
        for k in titles {
            key.insert(k.to_string(), k);
            key.insert(t(k).to_string(), k);
        }
        let mut fields: HashMap<String, Vec<&'static str>> = HashMap::new();
        let mut switches = HashSet::new();
        for &(field, title, shown) in LABELS {
            fields.entry(t(title).to_string()).or_default().push(field);
            if matches!(shown, Shown::Switch | Shown::Flipped) {
                switches.insert(t(title).to_string());
            }
        }
        for e in crate::dock_page::entries() {
            fields.entry(e.title.to_string()).or_default().push(e.field);
            // (a switch, and the magnification, whose first choice is Off)
            if matches!(e.control, crate::dock_page::Control::Switch(..) | crate::dock_page::Control::Magnify(..)) {
                switches.insert(e.title.to_string());
            }
        }
        for e in crate::desktop_page::entries() {
            fields.entry(e.title.to_string()).or_default().push(e.field);
            if matches!(e.control, crate::desktop_page::Control::Switch(..)) {
                switches.insert(e.title.to_string());
            }
        }
        Known { key, fields, switches }
    }
}

// ---------------------------------------------------------------- a setting's words, and its score

struct Indexed {
    title_ui: Words,
    title_en: Words,
    raw_ui: String,
    raw_en: String,
    syn: Words,
    old: Vec<(&'static str, Words)>,
    fields: Vec<&'static str>,
    desc: Words,
    page: Words,
    choices: Vec<Choice>,
    phrases: Vec<(Vec<String>, &'static str)>,
    switch: bool,
    popular: i32,
}

/// One thing that can be chosen in a setting: its name as shown, its words there and in English, and those names' own content words
/// (to know a query that is the whole name).
struct Choice {
    shown: String,
    words: Words,
    names: Vec<Vec<String>>,
}

fn choice(shown: &str) -> Choice {
    // (a name can be made of several texts: "Hızlı (varsayılan)" has no English as a whole, its parts have)
    let en: Vec<&str> = match crate::i18n::english_of(shown) {
        Some(en) => vec![en],
        None => shown.split(['(', ')', '（', '）', '/', '／']).filter_map(|part| crate::i18n::english_of(part.trim())).collect(),
    };
    let mut texts = vec![shown];
    texts.extend(en);
    Choice { shown: shown.to_string(), words: words_of(&texts), names: texts.iter().map(|t| parse(t).content).filter(|c| !c.is_empty()).collect() }
}

fn index(d: &Doc, known: &Known) -> Indexed {
    let key = known.key.get(&d.title).copied();
    let en = crate::i18n::english_of(&d.title).unwrap_or("");
    let desc_en = crate::i18n::english_of(&d.desc).unwrap_or("");
    let fields = known.fields.get(&d.title).cloned().unwrap_or_default();
    // (the field names are not words of the setting: "theme" and "animations" are fields too, and a query that says "theme"
    // means the word. A field is matched whole, by `score`)
    let syn_text: Vec<&str> = key.into_iter().flat_map(|k| WORDS.iter().filter(move |w| w.0 == k).map(|w| w.1)).collect();
    let (title_f, en_f) = (fold(&d.title), fold(en));
    let old = key
        .into_iter()
        .flat_map(|k| OLD_NAMES.iter().filter(move |o| o.0 == k).flat_map(|o| o.1.iter().copied()))
        .filter(|o| fold(o) != title_f && fold(o) != en_f)
        .map(|o| (o, words_of(&[o])))
        .collect();
    let phrases = key
        .into_iter()
        .flat_map(|k| PHRASES.iter().filter(move |p| p.0 == k))
        .flat_map(|(_, list, sentence)| list.iter().map(move |ph| (parse(ph).words, *sentence)))
        .filter(|(w, _)| !w.is_empty())
        .collect();
    Indexed {
        title_ui: words_of(&[&d.title]),
        title_en: words_of(&[en]),
        raw_ui: tokens(&d.title).join(" "),
        raw_en: tokens(en).join(" "),
        syn: words_of(&syn_text),
        old,
        fields,
        desc: words_of(&[&d.desc, desc_en, &d.keys]),
        page: words_of(&[&d.page]),
        choices: d.choices.iter().map(|c| choice(c)).collect(),
        phrases,
        switch: known.switches.contains(&d.title),
        popular: key.and_then(|k| POPULAR.iter().position(|p| *p == k)).map_or(0, |i| 30 - i as i32),
    }
}

/// Whether a phrase word is among the query's words: equal, or (from 4 letters) the start of one ("icon" of "icons", "work" of
/// "working"). A typo never makes this tier (design 3.3).
fn in_query(p: &str, q: &Query) -> bool {
    q.words.iter().any(|w| w == p || (p.chars().count() >= 4 && w.starts_with(p)))
}

/// The best way a word is in any of a setting's texts or its page's, its choices aside.
fn in_texts(ix: &Indexed, w: &str) -> Option<Kind> {
    [&ix.title_ui, &ix.title_en, &ix.syn, &ix.desc, &ix.page].into_iter().chain(ix.old.iter().map(|o| &o.1)).filter_map(|t| best_in(w, t)).max()
}

/// Whether a setting's texts hold the query only when a typo in it is forgiven ("night" for "right").
fn needs_typo(ix: &Indexed, q: &Query) -> bool {
    q.content.iter().any(|w| in_texts(ix, w) == Some(Kind::Typo))
}

/// The choice of a setting that answers the query, if one does: one choice holds at least one of the words, and those it does not
/// hold are in the setting's texts or its page's ("dock end task"). A typo never counts: there are many choices, and most are short.
fn by_choice<'a>(ix: &'a Indexed, q: &Query) -> Option<(&'a Choice, i32, bool)> {
    let elsewhere: Vec<bool> = q.content.iter().map(|w| in_texts(ix, w).is_some_and(|k| k > Kind::Typo)).collect();
    let mut best: Option<(&Choice, i32, bool)> = None;
    for c in &ix.choices {
        let found: Vec<Option<Kind>> = q.content.iter().map(|w| best_in(w, &c.words).filter(|k| *k > Kind::Typo)).collect();
        if found.iter().all(Option::is_none) || found.iter().zip(&elsewhere).any(|(k, other)| k.is_none() && !other) {
            continue;
        }
        let whole = c.names.contains(&q.content);
        let inner = found.into_iter().flatten().map(bonus).sum::<i32>();
        if best.as_ref().is_none_or(|b| (whole, inner) > (b.2, b.1)) {
            best = Some((c, inner, whole));
        }
    }
    best
}

/// The best way a setting matches the query, if it does: (tier, the order inside it, why, found by its page only).
fn score(ix: &Indexed, q: &Query) -> Option<(Tier, i32, Why, bool)> {
    let mut best: Option<(Tier, i32, Why, bool)> = None;
    let mut take = |c: (Tier, i32, Why, bool)| {
        if best.as_ref().is_none_or(|b| (c.0, c.1) > (b.0, b.1)) {
            best = Some(c);
        }
    };
    if q.raw == ix.raw_ui || (!ix.raw_en.is_empty() && q.raw == ix.raw_en) {
        take((Tier::Exact, 0, Why::Own, false));
    }
    // a field's name ("dock_autohide", or a pasted settings.toml line, "dock_autohide = true"): the query's first word, and a name
    // with an underscore or the query's only word, so that "theme" in a sentence is the word and not the field
    if q.content.first().is_some_and(|w| ix.fields.contains(&w.as_str()) && (w.contains('_') || q.content.len() == 1)) {
        take((Tier::Exact, 0, Why::Word(q.typed(0)), false));
    }
    for (words, sentence) in &ix.phrases {
        if words.iter().all(|p| in_query(p, q)) {
            take((Tier::Problem, 20 * words.len() as i32, Why::Problem(sentence), false));
        }
    }
    // each content word: how it matches in each of the setting's texts
    let mut all_ui = true;
    let (mut title, mut words, mut anywhere, mut paged) = (Some(0), Some(0), Some(0), true);
    let mut why = Why::Own;
    let mut matched = 0;
    for (i, w) in q.content.iter().enumerate() {
        let ui = best_in(w, &ix.title_ui);
        all_ui &= ui.is_some();
        let t = ui.max(best_in(w, &ix.title_en));
        let syn = best_in(w, &ix.syn);
        let old = ix.old.iter().filter_map(|(name, ws)| best_in(w, ws).map(|k| (k, *name))).max_by_key(|x| x.0);
        let own = t.max(syn).max(old.map(|o| o.0));
        let desc = own.max(best_in(w, &ix.desc));
        let page = desc.max(best_in(w, &ix.page));
        if t.is_none() && own.is_some() && why == Why::Own {
            why = if syn.is_some() { Why::Word(q.typed(i)) } else { Why::OldName(old.map_or("", |o| o.1)) };
        }
        title = title.zip(t).map(|(s, k)| s + bonus(k));
        words = words.zip(own).map(|(s, k)| s + bonus(k));
        anywhere = anywhere.zip(desc).map(|(s, k)| s + bonus(k));
        paged &= page.is_some();
        matched += usize::from(page.is_some());
    }
    // (the start of words or whole words is worth at most the room below the next tier; a typo always costs)
    let cap = |s: i32| s.min(90);
    let in_title = q.intent_words.iter().filter(|v| ix.title_ui.list.contains(v) || ix.title_en.list.contains(v)).count() as i32 * 20;
    let choice = by_choice(ix, q);
    if let Some((c, s, true)) = choice.as_ref().filter(|_| needs_typo(ix, q)) {
        // (the choice is the query as it is written, the other texts only look like it)
        take((Tier::Choice, cap(*s), Why::Choice(c.shown.clone()), false));
    } else if let Some(s) = title {
        take((Tier::Title, cap(s + in_title) + if all_ui { 10 } else { 0 }, Why::Own, false));
    } else if let Some(s) = words {
        take((Tier::Words, cap(s), why, false));
    } else if let Some(s) = anywhere {
        take((Tier::Anywhere, cap(s), Why::Own, false));
    } else if paged {
        // (only through the page's name or blurb: below the settings that name the words themselves, issue 4694)
        take((Tier::Anywhere, -30, Why::Own, true));
    } else if let Some((c, s, _)) = choice {
        take((Tier::Choice, cap(s), Why::Choice(c.shown.clone()), false));
    } else if q.content.len() >= 3 && matched + 1 >= q.content.len() {
        take((Tier::Partly, 0, Why::Own, false));
    }
    best.map(|(tier, inner, why, by_page)| (tier, inner + if q.offish && ix.switch { 50 } else { 0 }, why, by_page))
}

fn scored(ix: &[Indexed], q: &Query) -> Vec<Hit> {
    ix.iter().enumerate().filter_map(|(index, x)| score(x, q).map(|(tier, inner, why, by_page)| Hit { index, tier, whole: tier == Tier::Choice && by_choice(x, q).is_some_and(|c| c.2), why, inner, popular: x.popular, by_page })).collect()
}

/// The most settings a query finds by their choices alone.
const CHOICE_ROWS: usize = 5;

/// Keeps the choices many settings have ("Left", "Small", "Default") from filling the results. When more than [`CHOICE_ROWS`]
/// settings are found by a choice, only those whose choice is the whole query stay; when these are too many as well, the word says
/// nothing about which setting is meant, and none stays beside results of a better tier. With no such results the first ones stay.
fn thin_choices(hits: &mut Vec<Hit>) {
    let count = |hits: &[Hit], whole: bool| hits.iter().filter(|h| h.tier == Tier::Choice && (h.whole || !whole)).count();
    if count(hits, false) <= CHOICE_ROWS {
        return;
    }
    if count(hits, true) > 0 {
        hits.retain(|h| h.tier != Tier::Choice || h.whole);
    }
    let room = match count(hits, false) {
        n if n <= CHOICE_ROWS => return,
        _ if hits.iter().any(|h| h.tier > Tier::Choice) => 0,
        _ => CHOICE_ROWS,
    };
    let mut kept = 0;
    hits.retain(|h| {
        kept += usize::from(h.tier == Tier::Choice);
        h.tier != Tier::Choice || kept <= room
    });
}

/// The settings to search, with their words folded once (a search per keystroke then only compares).
pub(crate) struct Index {
    ix: Vec<Indexed>,
    lens: Vec<usize>,
}

impl Index {
    pub(crate) fn new(docs: &[Doc]) -> Self {
        let known = Known::new();
        Index { ix: docs.iter().map(|d| index(d, &known)).collect(), lens: docs.iter().map(|d| d.title.chars().count()).collect() }
    }

    /// The settings that match `query`, best first (design 3.2): the tiers, then inside a tier the order of [`Hit`], then the
    /// FAQ rank, then the shorter title; those found only through their page keep the pages' order. Nothing for a query of one
    /// letter, or of little words and verbs only ("how do i"), other than one verb alone ("hide").
    pub(crate) fn search(&self, query: &str) -> Vec<Hit> {
        if !is_searchable(query) {
            return Vec::new();
        }
        let q = parse(query);
        let mut hits = scored(&self.ix, &q);
        // a query that is the name of a choice has no typo in it: "night light" is not "right" and "light", which many settings hold
        let named = hits.iter().any(|h| h.whole);
        let meant = |h: &Hit, q: &Query| !named || h.tier == Tier::Choice || h.tier > Tier::Title || !needs_typo(&self.ix[h.index], q);
        hits.retain(|h| meant(h, &q));
        // "auto hide" for "autohide", "hyper mouse" for "HyperMouse": the words written together, when nothing better was found
        if q.content.len() >= 2 && hits.iter().all(|h| h.tier <= Tier::Anywhere) {
            let joined = Query { content: vec![q.content.concat()], shown: vec![q.shown.join(" ")], ..q.clone() };
            for mut h in scored(&self.ix, &joined).into_iter().filter(|h| meant(h, &joined)) {
                h.inner -= 40;
                match hits.iter_mut().find(|x| x.index == h.index) {
                    Some(x) if (h.tier, h.inner) > (x.tier, x.inner) => *x = h,
                    Some(_) => {}
                    None => hits.push(h),
                }
            }
        }
        hits.sort_by(|a, b| {
            let len = |h: &Hit| if h.by_page { 0 } else { self.lens[h.index] };
            (b.tier, b.inner, b.popular).cmp(&(a.tier, a.inner, a.popular)).then(len(a).cmp(&len(b))).then(a.index.cmp(&b.index))
        });
        thin_choices(&mut hits);
        hits
    }
}

/// [`Index::search`] over settings searched once (the tests'; the window keeps its [`Index`]).
#[cfg(test)]
pub(crate) fn search(docs: &[Doc], query: &str) -> Vec<Hit> {
    Index::new(docs).search(query)
}

/// Byte spans in `slice` matching an already-folded `needle`, skipping spaces so joined shortcuts like "Win + 空格" map back
/// to exact UTF-8 character boundaries in the original text.
fn folded_spans(slice: &str, needle: &str) -> Vec<Range<usize>> {
    let needle_chars: Vec<char> = needle.chars().collect();
    if needle_chars.is_empty() {
        return Vec::new();
    }
    let mut folded_chars: Vec<char> = Vec::new();
    let mut map: Vec<Range<usize>> = Vec::new();
    for (i, ch) in slice.char_indices() {
        if ch.is_whitespace() {
            continue;
        }
        let end = i + ch.len_utf8();
        for fc in fold(&slice[i..end]).chars() {
            folded_chars.push(fc);
            map.push(i..end);
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i + needle_chars.len() <= folded_chars.len() {
        if folded_chars[i..i + needle_chars.len()] == needle_chars[..] {
            out.push(map[i].start..map[i + needle_chars.len() - 1].end);
            i += needle_chars.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Where the query's words stand in a text (a title or a description as drawn), to draw them in bold (design 3.7).
/// CJK spans are highlighted to the matched substrings rather than the whole unspaced phrase, with overlapping spans merged so
/// GPUI receives strictly ordered, disjoint ranges.
pub(crate) fn marks(text: &str, query: &str) -> Vec<Range<usize>> {
    let q = parse(query);
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (r, w) in pieces(text) {
        if has_cjk(&w) {
            let slice = &text[r.clone()];
            for c in q.content.iter().filter(|c| !c.is_empty() && has_cjk(c)) {
                for (pos, m) in slice.match_indices(c.as_str()) {
                    spans.push((r.start + pos)..(r.start + pos + m.len()));
                }
            }
        } else {
            let parts: Vec<&str> = std::iter::once(w.as_str()).chain(w.split(['+', '-', '_', '.'])).collect();
            if q.content.iter().any(|c| parts.iter().any(|p| kind(c, p).is_some())) {
                spans.push(r);
            }
        }
    }
    // Mixed CJK shortcuts joined across '+' (e.g. "Win+空格" or "Win + 空格") are split by `pieces` but indexed together by
    // `tokens_at`; highlight their matched spans too.
    if q.content.iter().any(|c| c.contains('+') && has_cjk(c)) {
        for (r, w) in tokens_at(text) {
            if !w.contains('+') || !has_cjk(&w) {
                continue;
            }
            let slice = &text[r.clone()];
            for c in q.content.iter().filter(|c| c.contains('+') && has_cjk(c)) {
                for m in folded_spans(slice, c) {
                    spans.push((r.start + m.start)..(r.start + m.end));
                }
            }
        }
    }
    spans.sort_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for r in spans {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// For a query that found nothing: up to `n` settings whose titles come nearest it, letter for letter ("Did you mean", design
/// 3.7), nearest first; none further than two letters a word.
pub(crate) fn nearest(docs: &[Doc], query: &str, n: usize) -> Vec<usize> {
    let q = parse(query);
    if q.content.is_empty() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut near: Vec<(usize, usize, usize)> = docs
        .iter()
        .enumerate()
        .filter_map(|(i, d)| {
            let words = tokens(&d.title);
            let cost: usize = q.content.iter().map(|w| words.iter().map(|x| distance(w, x)).min().unwrap_or(usize::MAX).min(w.chars().count())).sum();
            (cost <= 2 * q.content.len() && cost < q.content.iter().map(|w| w.chars().count()).sum::<usize>()).then_some((cost, d.title.chars().count(), i))
        })
        .collect();
    near.sort();
    near.into_iter().filter(|x| seen.insert(docs[x.2].title.clone())).take(n).map(|x| x.2).collect()
}

/// The most results a page shows in the list; the rest are counted under them ("3 more on this page").
pub(crate) const GROUP_ROWS: usize = 5;

/// One page's part of the results (design 3.7).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Group<K> {
    /// The page.
    pub key: K,
    /// The results shown, as places in the list given to [`groups`].
    pub rows: Vec<usize>,
    /// The page's results not shown, and the first of them (where "N more" opens the page).
    pub more: usize,
    pub first_hidden: Option<usize>,
    /// The results that hold all but one word (tier 5), which stand apart under "Partly matching".
    pub partly: bool,
}

/// The results (each as its page and whether it is a partly match, best first) grouped by page, in the order of each page's best
/// result; the partly matches after all the others, grouped the same way.
pub(crate) fn groups<K: PartialEq + Copy>(found: &[(K, bool)]) -> Vec<Group<K>> {
    let mut out: Vec<Group<K>> = Vec::new();
    for partly in [false, true] {
        let from = out.len();
        for (i, &(key, p)) in found.iter().enumerate().filter(|x| x.1.1 == partly) {
            match out[from..].iter_mut().find(|g| g.key == key) {
                Some(g) if g.rows.len() < GROUP_ROWS => g.rows.push(i),
                Some(g) => {
                    g.more += 1;
                    g.first_hidden.get_or_insert(i);
                }
                None => out.push(Group { key, rows: vec![i], more: 0, first_hidden: None, partly: p }),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, t};
    use crate::settings_nav::Sub;

    #[test]
    fn a_query_is_read_as_people_write_it() {
        assert_eq!(tokens("How to disable media pop up?"), ["how", "to", "disable", "media", "pop", "up"]);
        assert_eq!(tokens("win + r, Alt+Tab; dock_autohide"), ["win+r", "alt+tab", "dock_autohide"]);
        assert_eq!(tokens("ctrl + shift + esc"), ["ctrl+shift+esc"]);
        assert_eq!(tokens("not hidden in the ^"), ["not", "hidden", "in", "the", "^"]);
        assert_eq!(tokens("how do i stop it from opening."), ["how", "do", "i", "stop", "it", "from", "opening"]);
        assert_eq!(tokens("Win+. ile emoji"), ["win+.", "ile", "emoji"]);
        assert_eq!(tokens("Dock'u otomatik gizle"), ["docku", "otomatik", "gizle"]);
        assert_eq!(tokens("GÖREV ÇUBUĞU ÇIKIYOR"), ["gorev", "cubugu", "cikiyor"]);
        let q = parse("Are there any way to disable alt tab from rusty files? i want to keep the dock");
        assert_eq!(q.content, ["alt", "tab", "keep", "dock"]);
        assert!(q.offish && q.words.contains(&"disable".to_string()));
        let q = parse("so how do i turn off this damn glass effect on the dock");
        assert_eq!(q.content, ["damn", "glass", "effect", "dock"]);
        assert!(q.words.contains(&"turn off".to_string()));
        assert!(parse("how do i").content.is_empty());
        assert!(parse("show me how to turn on").content.is_empty());
    }

    #[test]
    fn a_typo_is_forgiven_in_long_words_only() {
        assert_eq!(kind("dock", "lock"), None, "a four-letter word has no typo");
        assert_eq!(kind("thumbnials", "thumbnails"), Some(Kind::Typo));
        assert_eq!(kind("explroer", "explorer"), Some(Kind::Typo));
        assert_eq!(kind("magnifcation", "magnification"), Some(Kind::Typo));
        assert_eq!(kind("autohdie", "autohide"), Some(Kind::Typo));
        assert_eq!(kind("dock", "docku"), Some(Kind::Prefix));
        assert_eq!(kind("d", "dock"), None, "a one-letter word is no start of one");
        assert_eq!(distance("transparancy", "transparency"), 1);
    }

    /// The settings whose rows are drawn only by a builder that needs the window (`cx`), so that neither `LABELS` nor the Dock's
    /// or the desktop's entries hold them: their Turkish titles and pages, written out. Each title must still stand in the pages'
    /// source as a text of its own, so that renaming the row breaks this list and not, silently, the search.
    const DRAWN_WITH_CX: &[(&str, Sub)] = &[
        ("Cam", Sub::AppearanceGlass),
        ("Her zaman klasik Windows menüsü", Sub::ContextMenu),
        ("rustyfiles nasıl çalışsın", Sub::WindowsExplorer),
        ("Windows başladığında rustyfiles'ı aç", Sub::WindowsStartup),
        ("Oturum açıldığında rustyfiles'ı aç", Sub::WindowsStartup),
        ("Ayarları dışa aktar", Sub::GeneralBackup),
        ("Ayarları içe aktar", Sub::GeneralBackup),
        ("Tüm ayarları varsayılanlara döndür", Sub::GeneralBackup),
        ("Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın", Sub::WindowsExplorer),
        ("Windows kabuğu olarak rustyfiles (deneysel)", Sub::WindowsExplorer),
        ("Düzenini değiştirdiğiniz klasörler kendi düzenini korur", Sub::FilesLayout),
        ("Bildirim alanında DirectLook simgesi", Sub::LookWindow),
    ];

    /// The source of the pages that draw the rows of [`DRAWN_WITH_CX`].
    const PAGES_SOURCE: &[&str] = &[include_str!("settings_view.rs")];

    /// Every key the search's tables use names a setting the pages draw today (design 5.2 #7: "every key is an existing setting"):
    /// a `LABELS` title, a Dock or desktop entry's title, or one of [`DRAWN_WITH_CX`]; and every sentence shown under a result has
    /// its English.
    #[test]
    fn the_words_point_at_real_settings() {
        let has = |s: &str| crate::i18n_en::EN.iter().any(|(tr, _)| *tr == s);
        crate::i18n::set(Lang::Tr);
        let mut real: HashSet<&str> = LABELS.iter().map(|l| l.1).collect();
        real.extend(crate::dock_page::entries().iter().map(|e| e.title));
        real.extend(crate::desktop_page::entries().iter().map(|e| e.title));
        for (title, _) in DRAWN_WITH_CX {
            assert!(PAGES_SOURCE.iter().any(|src| src.contains(&format!("\"{title}\""))), "no page draws {title:?} any more");
            assert!(!real.contains(title), "{title:?} is in LABELS or the entries: it needs no place in DRAWN_WITH_CX");
            real.insert(*title);
        }
        let keys = WORDS.iter().map(|w| w.0).chain(OLD_NAMES.iter().map(|o| o.0)).chain(PHRASES.iter().map(|p| p.0)).chain(POPULAR.iter().copied());
        let mut missing: Vec<&str> = keys.filter(|k| !real.contains(k)).collect();
        missing.sort();
        missing.dedup();
        assert!(missing.is_empty(), "no setting is called so any more: {missing:?}");
        for (_, list, sentence) in PHRASES {
            assert!(sentence.is_empty() || has(sentence), "{sentence:?} has no English");
            for ph in *list {
                assert!(!parse(ph).words.is_empty(), "{ph:?} is only little words");
            }
        }
        // (thirty FAQ rows; the two taskbar-layout switches are one choice since M27; and the thumbnails' switch)
        assert_eq!(POPULAR.len(), 30);
        assert_eq!(WORDS.iter().map(|w| w.0).collect::<HashSet<_>>().len(), WORDS.len(), "a title twice in the words");
    }

    /// The page a field's row is on today (for the test settings' page words).
    fn sub_of(field: &str) -> Sub {
        crate::settings_reset::sub_of_field(field).unwrap_or(Sub::GeneralLanguage)
    }

    /// The settings as the window finds them, as far as they can be made without a window: every Dock and desktop entry, every
    /// labelled field (`settings_spec::LABELS`) and the rows drawn with a window ([`DRAWN_WITH_CX`]), in the active language. The
    /// tables' keys are not added: a key whose row is gone must fail the golden queries, not find a setting made up for it.
    fn corpus() -> Vec<Doc> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut add = |title: &str, desc: &str, sub: Sub, choices: Vec<String>| {
            if seen.insert(title.to_string()) {
                out.push(Doc { title: title.into(), desc: desc.into(), page: crate::settings_view::page_words(sub), choices, ..Default::default() });
            }
        };
        for e in crate::dock_page::entries() {
            add(e.title, e.desc.unwrap_or(""), e.section.sub(), crate::dock_page::choice_names(&e));
        }
        for e in crate::desktop_page::entries() {
            add(e.title, e.desc, Sub::Desktop, Vec::new());
        }
        for &(field, title, _) in LABELS {
            add(t(title), "", sub_of(field), Vec::new());
        }
        for &(title, sub) in DRAWN_WITH_CX {
            add(t(title), "", sub, Vec::new());
        }
        out
    }

    fn first(docs: &[Doc], q: &str) -> Option<String> {
        search(docs, q).first().map(|h| docs[h.index].title.clone())
    }

    fn in_lang(lang: Lang, body: impl Fn(&[Doc])) {
        crate::i18n::set(lang);
        let docs = corpus();
        body(&docs);
        crate::i18n::set(Lang::Tr);
    }

    /// Design 3.9: each query gives its setting first, by the labels of section 2 (M24).
    #[test]
    fn the_golden_queries_give_their_setting_first() {
        let golden: &[(&str, &str)] = &[
            ("thumbnials", "Küçük resimleri göster"),
            ("taskbar slides up", "Windows görev çubuğu hiç kayarak çıkmasın"),
            ("media pop up", "HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)"),
            ("beta", "Güncelleme kanalı"),
            ("obs", "Pencere arka planı"),
            ("screenshot black", "Pencere arka planı"),
            ("wallpaper engine", "Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)"),
            ("dock bigger", "Dock boyutu"),
            ("center start", "Görev çubuğu düzeni"),
            ("default file manager", "Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın"),
            ("give explorer back", "rustyfiles nasıl çalışsın"),
            ("take beta versions too", "Güncelleme kanalı"),
            ("autohdie", "Dock'u otomatik gizle"),
            ("zero growth", "Pencere büyütülünce Dock küçülsün"),
            ("christmas", "Yılbaşı süsleri"),
            ("free space", "Sürücü alanı sayıyla"),
            ("win+v", "Win+V ile rustyfiles pano geçmişini aç"),
            ("win v taken", "Win+V diğer programlara kalsın"),
            ("win shift s taken", "Win+Shift+S diğer programlara kalsın"),
            ("export", "Ayarları dışa aktar"),
            ("high cpu", "Çizim"),
            ("dock_autohide", "Dock'u otomatik gizle"),
            ("magnifcation", "Simge büyütme"),
            ("turn off hyperisland", "HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)"),
        ];
        // (English words are searched in every language, so the English queries hold in the Turkish interface too)
        for lang in [Lang::En, Lang::Tr] {
            in_lang(lang, |docs| {
                for (q, want) in golden {
                    assert_eq!(first(docs, q).as_deref(), Some(t(want)), "{q:?} in {lang:?}: {:?}", search(docs, q).iter().take(4).map(|h| &docs[h.index].title).collect::<Vec<_>>());
                }
            });
        }
        in_lang(Lang::Tr, |docs| {
            // (the word under the result is the one typed, marks and all, not the folded "gorunmuyor")
            let hit = search(docs, "görünmüyor").into_iter().find(|h| docs[h.index].title == "Pencere arka planı");
            assert_eq!(hit.map(|h| h.why), Some(Why::Word("görünmüyor".into())));
            // ("cam" is the Glass choice's own title since it exists, design 3.9: M15)
            for (q, want) in [("cam", "Cam"), ("görev çubuğu çıkıyor", "Windows görev çubuğu hiç kayarak çıkmasın"), ("gorev cubugu cikiyor", "Windows görev çubuğu hiç kayarak çıkmasın")] {
                assert_eq!(first(docs, q).as_deref(), Some(want), "{q:?}");
            }
            // issue 3546: Russian everyday words find their setting in any interface language, a typo forgiven
            for (q, want) in [("значки растут при наведении", "Simge büyütme"), ("открывать папки одним кликом", "Öğeleri tek tıklamayla aç"), ("убрать стекло", "Değiştiricinin arkasında cam"), ("значкм растут", "Simge büyütme")] {
                assert_eq!(first(docs, q).as_deref(), Some(want), "{q:?}: {:?}", search(docs, q).iter().take(4).map(|h| &docs[h.index].title).collect::<Vec<_>>());
            }
        });
        in_lang(Lang::En, |docs| {
            // (an old name says so)
            let hits = search(docs, "take beta versions too");
            assert_eq!(hits[0].why, Why::OldName("Take beta versions too"));
            // (the words people use say which one matched)
            assert_eq!(search(docs, "obs")[0].why, Why::Word("obs".into()));
            // (as it was typed, capitals kept)
            assert_eq!(search(docs, "OBS")[0].why, Why::Word("OBS".into()));
            // typos still find their setting somewhere
            for (q, want) in [("transparancy", "Dock saydamlığı"), ("explroer", "Explorer pencereleri rustyfiles'a taşınsın")] {
                assert!(search(docs, q).iter().any(|h| docs[h.index].title == t(want)), "{q:?}");
            }
            // Alt+Tab has its own switch since M28 (design 6.1): it comes first, and its page's rows are near the top
            let hits = search(docs, "alt tab");
            let top = &docs[hits[0].index];
            assert_eq!(top.title, t("Alt+Tab rustyfiles'ın pencere değiştiricisini açsın"));
            assert!(hits.iter().take(5).any(|h| docs[h.index].page.contains("Alt+Tab")), "no row of the Alt+Tab page");
        });
    }

    /// Design 3.9, F3e: the questions as people wrote them, typos and capitals kept, give their setting first.
    #[test]
    fn the_literal_faq_sentences_give_their_setting_first() {
        let faq: &[(&str, &str)] = &[
            ("How to disable media pop up?", "HyperIsland: ses, medya ve aygıtlar için açılan ada (deneysel)"),
            ("So how do I turn off this damn glass effect on the dock", "Düz Dock (camsız)"),
            // (Alt+Tab's own switch since M28; the line under the result says the Dock stays)
            ("Are there any way to disable alt tab from rusty files? i want to keep the dock", "Alt+Tab rustyfiles'ın pencere değiştiricisini açsın"),
            ("how can i make the tray icons show the the control center, not hidden in the ^", "Tüm tepsi simgeleri adada (^ paneli olmadan)"),
            ("how can i disable animations entirely? so it doesnt go magnify the icons", "Simge büyütme"),
            ("One bar setting does not work", "Dock için ekranda yer ayır"),
            ("Wallpaper engine not working", "Hareketli duvar kâğıtlarıyla çalış (Wallpaper Engine, Lively)"),
            ("I tried switching to Stable, but the app stayed on the beta after restart", "Güncelleme kanalı"),
            ("HOW SHOULD MAKE RUSTFILES THE DEFAULT MANAGER AND DISABLE THE FILE EXPLORER", "Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın"),
            ("is there a way to replace normal file explorer for this? like when using win + r", "Klasörler, Win+E ve Dosya Gezgini rustyfiles'ta açılsın"),
            ("how do i stop it from opening.", "Windows başladığında rustyfiles'ı aç"),
            ("does it have an auto hide feature", "Dock'u otomatik gizle"),
        ];
        in_lang(Lang::En, |docs| {
            for (q, want) in faq {
                assert_eq!(first(docs, q).as_deref(), Some(t(want)), "{q:?}: {:?}", search(docs, q).iter().take(4).map(|h| &docs[h.index].title).collect::<Vec<_>>());
            }
            // (a problem phrase shows its sentence)
            assert!(matches!(search(docs, "One bar setting does not work")[0].why, Why::Problem(s) if !s.is_empty()));
        });
    }

    /// A verb alone is the word that is meant: "hide" showed an empty page, neither results nor "no setting matches", while a score of
    /// settings have it in their title. In a longer query it still says nothing about which setting is meant.
    #[test]
    fn a_verb_alone_finds_the_settings_that_hold_it() {
        in_lang(Lang::En, |docs| {
            for q in ["hide", "Hide ", "hide.", "how do i hide"] {
                assert!(is_searchable(q), "{q:?}");
                let found: Vec<&str> = search(docs, q).iter().map(|h| docs[h.index].title.as_str()).collect();
                assert!(found.contains(&t("Dock'u otomatik gizle")), "{q:?}: {found:?}");
                let top = &found[..10.min(found.len())];
                assert!(top.len() == 10 && top.iter().all(|f| f.to_lowercase().contains("hid")), "{q:?}: {top:?}");
            }
            for q in ["turn off", "hide show", "get rid of"] {
                assert!(!is_searchable(q), "{q:?}");
            }
            assert_eq!(first(docs, "hide dock").as_deref(), Some(t("Dock'u otomatik gizle")));
        });
        in_lang(Lang::Tr, |docs| assert!(search(docs, "gizle").iter().any(|h| docs[h.index].title == "Dock'u otomatik gizle")));
    }

    /// Design 3.9: little words alone, one letter, or nothing find nothing; every setting is found first by its own title, in
    /// both languages.
    #[test]
    fn every_setting_is_found_by_its_own_title() {
        for lang in [Lang::En, Lang::Tr] {
            in_lang(lang, |docs| {
                for q in ["how do i", "d", "", "  ", "the", "turn off"] {
                    assert!(search(docs, q).is_empty(), "{q:?} in {lang:?}");
                    assert!(!is_searchable(q), "{q:?}");
                }
                assert!(is_searchable("dock") && is_searchable("turn off dock"));
                let index = Index::new(docs);
                for d in docs {
                    let found = index.search(&d.title).first().map(|h| docs[h.index].title.as_str());
                    assert_eq!(found, Some(d.title.as_str()), "{:?} in {lang:?}", d.title);
                }
            });
        }
    }

    /// Issue 7195: a setting is found by the name of a choice in it, in the shown language and in English, below the settings whose
    /// own texts hold the words, and the result says which choice it was.
    #[test]
    fn a_setting_is_found_by_the_name_of_a_choice() {
        for lang in [Lang::En, Lang::Tr] {
            crate::i18n::set(lang);
            let menu = Doc { title: t("Sağ tık menüsünde gösterilenler").into(), page: "Dock".into(), choices: vec![t("Görevi sonlandır").into(), t("Özellikler").into()], ..Default::default() };
            let told = Doc { title: "Middle click".into(), desc: "Runs End task".into(), ..Default::default() };
            let docs = [menu, told];
            let hits = search(&docs, "end task");
            assert_eq!(hits.iter().map(|h| (h.index, h.tier)).collect::<Vec<_>>(), [(1, Tier::Anywhere), (0, Tier::Choice)], "{lang:?}");
            assert_eq!(hits[1].why, Why::Choice(t("Görevi sonlandır").into()));
            // the start of a word, and a word of its page beside the choice's
            assert_eq!(search(&docs, "dock end ta").first().map(|h| h.index), Some(0), "{lang:?}");
            // the words of two choices are not one choice; a typo is not forgiven here
            assert!(search(&docs, "task properties").is_empty(), "{lang:?}");
            assert!(search(&docs, "properteis").is_empty(), "{lang:?}");
        }
        crate::i18n::set(Lang::Tr);
        let docs = [Doc { title: "x".into(), choices: vec![format!("{} (120 px)", t("Görevi sonlandır"))], ..Default::default() }];
        assert_eq!(search(&docs, "end task").len(), 1, "a name made of parts has the English of its parts");
        assert_eq!(search(&docs, "görevi").len(), 1);
    }

    /// Issue 7195: the name of a choice is not taken for a misspelt other word: "night light" found every setting with "right" and
    /// "light" in it, above the one with that choice.
    #[test]
    fn the_name_of_a_choice_is_not_a_typo() {
        let docs = [
            Doc { title: "Light theme".into(), desc: "Beside the right pane".into(), ..Default::default() },
            Doc { title: "Shown in the control centre".into(), desc: "Light, at the right".into(), choices: vec!["Night light".into(), "Sound".into()], ..Default::default() },
            // ("nightlight", the words written together, looks like this one)
            Doc { title: "Performance mode".into(), desc: "A plain highlight".into(), ..Default::default() },
        ];
        let found = |q: &str| search(&docs, q).iter().map(|h| (h.index, h.tier)).collect::<Vec<_>>();
        assert_eq!(found("night light"), [(1, Tier::Choice)]);
        // a word that is no choice is forgiven as before
        assert_eq!(found("rihgt").len(), 2);
    }

    /// Issue 7195: a choice many settings have does not fill the results.
    #[test]
    fn a_choice_many_settings_have_does_not_fill_the_results() {
        let doc = |title: &str, choice: &str| Doc { title: title.into(), choices: vec![choice.into()], ..Default::default() };
        let mut docs: Vec<Doc> = (0..CHOICE_ROWS).map(|i| doc(&format!("Place {i}"), "Left")).collect();
        assert_eq!(search(&docs, "left").len(), CHOICE_ROWS);
        // the choices that only hold the word go first
        docs.push(doc("Buttons", "Left and right"));
        assert_eq!(search(&docs, "left").len(), CHOICE_ROWS);
        assert!(search(&docs, "left").iter().all(|h| docs[h.index].title != "Buttons"));
        assert_eq!(search(&docs, "left right").len(), 1);
        // too many are the word itself: the first ones stay only while nothing better is found
        docs.push(doc("Side", "Left"));
        assert_eq!(search(&docs, "left").len(), CHOICE_ROWS);
        docs.push(Doc { title: "Left island".into(), ..Default::default() });
        let hits = search(&docs, "left");
        assert_eq!(hits.iter().map(|h| docs[h.index].title.as_str()).collect::<Vec<_>>(), ["Left island"]);
    }

    /// Design 3.7, the structure of the results: by page in the order of each page's best, five a page and the rest counted, the
    /// partly matches apart and last.
    #[test]
    fn the_results_are_grouped_by_page() {
        let found = [('a', false), ('b', false), ('a', false), ('a', true), ('a', false), ('a', false), ('a', false), ('a', false), ('c', true), ('b', false)];
        let g = groups(&found);
        assert_eq!(g.iter().map(|g| (g.key, g.partly)).collect::<Vec<_>>(), [('a', false), ('b', false), ('a', true), ('c', true)]);
        assert_eq!(g[0].rows, [0, 2, 4, 5, 6]);
        assert_eq!((g[0].more, g[0].first_hidden), (1, Some(7)));
        assert_eq!((g[1].rows.clone(), g[1].more), (vec![1, 9], 0));
        assert_eq!(g[2].rows, [3]);
        assert!(groups::<char>(&[]).is_empty());
    }

    #[test]
    fn the_words_found_are_marked_and_a_miss_has_near_titles() {
        let text = "Show thumbnails in the List layout";
        let m: Vec<&str> = marks(text, "thumbnials list").into_iter().map(|r| &text[r]).collect();
        assert_eq!(m, ["thumbnails", "List"]);
        let docs = vec![Doc { title: "Show thumbnails".into(), ..Default::default() }, Doc { title: "Folder tree".into(), ..Default::default() }];
        assert_eq!(nearest(&docs, "thumbnale", 3), [0]);
        assert!(nearest(&docs, "zzzz", 3).is_empty());
    }

    #[test]
    fn cjk_queries_split_punctuation_match_substrings_and_mark_spans() {
        // CJK punctuation and CJK / Latin boundaries split into separate tokens
        assert_eq!(tokens("使用自有剪贴板历史记录（实验性）"), ["使用自有剪贴板历史记录", "实验性"]);
        assert_eq!(tokens("浅色和深色主题、背景、图标主题、字体"), ["浅色和深色主题", "背景", "图标主题", "字体"]);
        assert_eq!(tokens("自动隐藏Dock"), ["自动隐藏", "dock"]);
        assert_eq!(tokens("用Win+V打开剪贴板，重启后生效。"), ["用", "win+v", "打开剪贴板", "重启后生效"]);
        assert_eq!(tokens("Dockを自動非表示"), ["dock", "を自動非表示"]);

        // single CJK char stays unsearchable, while multi-char or mixed queries work
        assert!(!is_searchable("隐"));
        assert!(is_searchable("隐藏"));
        assert!(is_searchable("3秒"));

        // Exact > Prefix > Contains ordering, CJK scripts, and no false-positive CJK typo or Latin substring matches
        assert_eq!(kind("隐藏", "隐藏"), Some(Kind::Exact));
        assert_eq!(kind("隐藏", "隐藏扩展名"), Some(Kind::Prefix));
        assert_eq!(kind("隐藏", "自动隐藏程序坞"), Some(Kind::Contains));
        assert_eq!(kind("副檔名", "顯示副檔名"), Some(Kind::Contains));
        assert_eq!(kind("非表示", "自動的に非表示"), Some(Kind::Contains));
        assert_eq!(kind("확장자", "파일확장자"), Some(Kind::Contains));
        assert_eq!(kind("不显示隐藏", "显示隐藏"), None);
        assert_eq!(kind("火星探险队", "显示隐藏项"), None);
        assert_eq!(kind("ock", "dock"), None);

        let docs = [
            Doc { title: "显示隐藏项目".into(), ..Default::default() },
            Doc { title: "隐藏扩展名".into(), ..Default::default() },
            Doc { title: "隐藏".into(), ..Default::default() },
            Doc { title: "3秒后自动收起".into(), ..Default::default() },
            Doc { title: "选项列表".into(), choices: vec!["快速（默认）".into()], ..Default::default() },
        ];
        let titles = |q: &str| search(&docs, q).into_iter().map(|h| docs[h.index].title.as_str()).collect::<Vec<_>>();
        assert_eq!(titles("隐藏"), ["隐藏", "隐藏扩展名", "显示隐藏项目"]);
        assert_eq!(titles("扩展名"), ["隐藏扩展名"]);
        assert_eq!(titles("3秒"), ["3秒后自动收起"]);
        assert_eq!(titles("默认"), ["选项列表"]);

        // Substring highlights are exact, sorted, and disjoint (merged on overlap), including mixed CJK shortcuts
        let check_marks = |text: &str, q: &str, want: &[&str]| {
            let ranges = marks(text, q);
            for w in ranges.windows(2) {
                assert!(w[0].end < w[1].start, "overlapping or unsorted marks {ranges:?} for {text:?} / {q:?}");
            }
            let got: Vec<&str> = ranges.into_iter().map(|r| &text[r]).collect();
            assert_eq!(got, want, "{text:?} / {q:?}");
        };
        check_marks("显示隐藏项目和系统文件", "隐藏 文件", &["隐藏", "文件"]);
        check_marks("显示隐藏文件", "隐藏 隐藏文件", &["隐藏文件"]);
        check_marks("自动隐藏Dock", "隐藏 dock", &["隐藏Dock"]);
        check_marks("浅色和深色主题、字体", "字体", &["字体"]);
        check_marks("Win+空格", "Win+空格", &["Win+空格"]);
        check_marks("按Win+空格切换输入法", "Win+空格", &["Win+空格"]);
        check_marks("按 Win + 空格 切换输入法", "Win+空格", &["Win + 空格"]);
        check_marks("Dockを自動非表示", "非表示", &["非表示"]);
        check_marks("파일확장자 표시", "확장자", &["확장자"]);
    }

    #[test]
    fn chinese_settings_are_found_by_substrings_and_titles() {
        let zh = Lang::from_code("zh-Hans");
        in_lang(zh, |docs| {
            let index = Index::new(docs);
            let has_title = |q: &str, key: &'static str| index.search(q).iter().any(|h| docs[h.index].title == t(key));
            assert!(has_title("扩展名", "Dosya uzantılarını göster"));
            assert!(has_title("缩略图", "Küçük resimleri göster"));
            assert!(has_title("程序坞", "Dock'u otomatik gizle"));
            assert!(has_title("隐藏", "Dock'u otomatik gizle"));
            assert!(has_title("剪贴板", "Win+V ile rustyfiles pano geçmişini aç"));
            assert!(has_title("字体", "Dock Windows'un yazı tipini kullansın"));

            // Every Chinese setting is still found first by its own title
            for d in docs {
                if !is_searchable(&d.title) {
                    continue;
                }
                let found = index.search(&d.title).first().map(|h| docs[h.index].title.as_str());
                assert_eq!(found, Some(d.title.as_str()), "{:?} in zh-Hans", d.title);
            }
        });
    }
}
