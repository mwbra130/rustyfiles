use std::sync::Arc;

/// Windows file attribute bits we care about (same values as FILE_ATTRIBUTE_*).
pub mod attrs {
    pub const READONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const SYSTEM: u32 = 0x4;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const REPARSE_POINT: u32 = 0x400;
    pub const COMPRESSED: u32 = 0x800;
    pub const OFFLINE: u32 = 0x1000;
    pub const ENCRYPTED: u32 = 0x4000;
    pub const RECALL_ON_OPEN: u32 = 0x40000;
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Dir,
    File,
}

/// One item inside a directory listing. The parent path is stored once on the listing,
/// so an entry only carries its own name (keeps 100k-item folders compact).
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: Arc<str>,
    /// Lower-case extension without the dot ("" for none / directories).
    pub ext: Arc<str>,
    pub kind: EntryKind,
    pub size: u64,
    /// Unix time in milliseconds (0 = unknown).
    pub modified_ms: i64,
    pub created_ms: i64,
    pub attrs: u32,
    /// The name Explorer shows for a folder with a localized name (desktop.ini
    /// `LocalizedResourceName`: Downloads → "İndirilenler"). The real name stays in `name`.
    pub label: Option<Arc<str>>,
    /// A symbolic link or a junction: the item stands for another place (issue 50: "it does not highlight them like regular Windows
    /// File Explorer, this misleads the user into thinking the folders/files are not in place"). The list marks it with Explorer's
    /// arrow. Other reparse points (cloud placeholders, deduplicated files) are not links. Set by the folder listing.
    pub link: bool,
    /// An item of a cloud sync folder, whether or not it is on this device: it carries a Cloud Files placeholder tag (some providers
    /// mark their folders only with the tag, without the "online only" attributes, issue 1719: Huawei Family Storage) or it stands
    /// inside a registered sync root (a folder on this device has no tag left, issue 4222). Set by the folder listing.
    pub cloud: bool,
    /// Linux: an execute bit is set (issue 4512), read from the same metadata as the size. Always false on Windows.
    pub executable: bool,
    /// Linux: the name on the disk when it is not text. A name there is bytes, and an old disk or archive can hold some that are not
    /// UTF-8. `name` is then only what is shown, and no file has that name. `None` for every other item.
    pub real_name: Option<Arc<std::ffi::OsString>>,
}

impl Entry {
    pub fn new(name: &str, kind: EntryKind, size: u64, modified_ms: i64, created_ms: i64, attrs: u32) -> Self {
        let ext = match name.rfind('.') {
            Some(i) if kind == EntryKind::File && i > 0 && i + 1 < name.len() => shared_ext(&name[i + 1..]),
            _ => shared_ext(""),
        };
        Self { name: name.into(), ext, kind, size, modified_ms, created_ms, attrs, label: None, link: false, cloud: false, executable: false, real_name: None }
    }

    /// The name to show (and sort and type-select by): the localized one when there is one.
    pub fn shown(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }

    /// Where the item is, in its folder `dir`. (`dir.join(&*e.name)` finds nothing for a name that is not text.)
    pub fn path_in(&self, dir: &std::path::Path) -> std::path::PathBuf {
        match &self.real_name {
            Some(real) => dir.join(&**real),
            None => dir.join(&*self.name),
        }
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }
    pub fn is_hidden(&self) -> bool {
        self.attrs & attrs::HIDDEN != 0
    }
    pub fn is_system(&self) -> bool {
        self.attrs & attrs::SYSTEM != 0
    }
    pub fn is_symlink(&self) -> bool {
        self.attrs & attrs::REPARSE_POINT != 0
    }
    /// Cloud placeholder not present locally (OneDrive "online-only").
    pub fn is_cloud_placeholder(&self) -> bool {
        self.attrs & (attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS) != 0
    }
    /// Name without the extension (for rename selection).
    pub fn stem_len(&self) -> usize {
        // From the original name: `ext` is lower-cased and may differ in byte length
        // (e.g. "İ" → "i̇"), so never derive offsets from it.
        if self.ext.is_empty() {
            return self.name.len();
        }
        match self.name.rfind('.') {
            Some(i) if i > 0 => i,
            _ => self.name.len(),
        }
    }
}

/// The choices of the "Filter by" strip beside its name. Files alone are judged: folders stay, so that one can go on through them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picks {
    /// Extensions (lower case) of the types chosen; empty = every type.
    pub exts: std::collections::BTreeSet<String>,
    /// The files of `exts` are left out instead of being the only ones.
    pub without_exts: bool,
    /// Changed at this time or later.
    pub since_ms: Option<i64>,
    /// `since_ms` is about the time a file was created.
    pub by_created: bool,
    /// The smallest and the largest size of each step chosen; empty = every size.
    pub sizes: Vec<(u64, u64)>,
    /// The files that have a tag chosen; `None` = tags do not matter.
    pub tagged: Option<Tagged>,
    /// The files of `tagged` are left out instead of being the only ones.
    pub without_tagged: bool,
    pub without_folders: bool,
}

/// Which files have a tag chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tagged {
    /// Names (lower case) in the one folder that is listed.
    Names(std::sync::Arc<std::collections::HashSet<String>>),
    /// Paths (`navtree::norm`), for a list from several folders, such as a search's results. An entry does not know its folder, so
    /// the list itself compares these.
    Paths(std::sync::Arc<std::collections::HashSet<String>>),
}

impl Picks {
    pub fn is_empty(&self) -> bool {
        *self == Picks::default()
    }

    /// The paths the list has to compare itself.
    pub fn tagged_paths(&self) -> Option<&std::collections::HashSet<String>> {
        match &self.tagged {
            Some(Tagged::Paths(paths)) => Some(paths),
            _ => None,
        }
    }

    fn keeps(&self, e: &Entry) -> bool {
        if e.is_dir() {
            return !self.without_folders;
        }
        let changed = if self.by_created { e.created_ms } else { e.modified_ms };
        (self.exts.is_empty() || self.exts.contains(&*e.ext) != self.without_exts)
                && self.since_ms.is_none_or(|since| changed >= since)
                && (self.sizes.is_empty() || self.sizes.iter().any(|(least, most)| (*least..=*most).contains(&e.size)))
                && match &self.tagged {
                    Some(Tagged::Names(names)) => tagged_name(names, &e.name) != self.without_tagged,
                    Some(Tagged::Paths(_)) | None => true,
                }
    }
}

/// Is `name`, lower-cased, one of the tagged `names` (themselves lower case, made with
/// `to_lowercase` where the strip builds the set)? A name that is plain ASCII with no capital in
/// it is its own lower case, so it is looked up as it stands; any other name is lower-cased into
/// a buffer kept per thread, so filtering a folder makes no string per file. The one name that
/// still makes its own string is one with a capital sigma: `str::to_lowercase` writes a final
/// `ς` where `char::to_lowercase` writes `σ`, and the set holds what `str::to_lowercase` wrote.
fn tagged_name(names: &std::collections::HashSet<String>, name: &str) -> bool {
    if !name.bytes().any(|b| !b.is_ascii() || b.is_ascii_uppercase()) {
        return names.contains(name);
    }
    if name.contains('Σ') {
        return names.contains(&name.to_lowercase());
    }
    thread_local! {
        static LOWERED: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    LOWERED.with(|buf| {
        let mut buf = buf.borrow_mut();
        buf.clear();
        if name.is_ascii() {
            buf.push_str(name);
            buf.make_ascii_lowercase();
        } else {
            for c in name.chars() {
                if c.is_ascii() {
                    buf.push(c.to_ascii_lowercase());
                } else {
                    buf.extend(c.to_lowercase());
                }
            }
        }
        names.contains(buf.as_str())
    })
}

/// Visibility filter applied on top of a listing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub show_hidden: bool,
    pub show_system: bool,
    /// Names starting with "." count as hidden (Settings: "show dot files" off).
    pub dot_hidden: bool,
    /// Files whose name matches one of these are left out, hidden items shown or not (Settings: "Hide files by name", issue 3794).
    /// Made by [`name_patterns`]; empty = none.
    pub hide_names: Vec<String>,
    /// Case-insensitive substring on the name; empty = no filter.
    pub query: String,
    /// Open/Save dialog: files are shown only when they match these patterns ("*.txt;*.md");
    /// empty = all. Folders always show.
    pub patterns: String,
    /// Open/Save dialog picking a folder: files are hidden.
    pub folders_only: bool,
    pub picks: Picks,
}

impl Filter {
    /// The filter with its query and patterns taken apart once, for matching many entries (also
    /// from several threads): unlike [`accepts`](Self::accepts) it neither borrows a per-thread
    /// cache nor compares the query text for every name.
    pub fn prepare(&self) -> PreparedFilter<'_> {
        let query = (!self.query.is_empty()).then(|| Query::new(&self.query));
        let patterns: Vec<_> = folded_patterns(&self.patterns).collect();
        let patterns_match_all = patterns.iter().any(|p| p == "*" || p == "*.*");
        PreparedFilter { filter: self, query, patterns, patterns_match_all }
    }

    /// The indices of `sorted` whose entries the filter accepts, in the same order as `sorted`.
    /// For a large list with a query, dialog patterns, hidden names or tagged names to look up,
    /// the pass is spread over the cores.
    pub fn filter_indices(&self, entries: &[Entry], sorted: &[u32]) -> Vec<u32> {
        const SPREAD_FROM: usize = 20_000;
        let plan = self.prepare();
        let expensive = !self.query.is_empty() || !self.patterns.is_empty() || !self.hide_names.is_empty() || matches!(self.picks.tagged, Some(Tagged::Names(_)));
        if expensive && sorted.len() >= SPREAD_FROM && rayon::current_num_threads() > 1 {
            use rayon::prelude::*;
            sorted.par_iter().copied().filter(|&i| plan.accepts(&entries[i as usize])).collect()
        } else {
            sorted.iter().copied().filter(|&i| plan.accepts(&entries[i as usize])).collect()
        }
    }

    pub fn accepts(&self, e: &Entry) -> bool {
        self.keeps(e, || matches_patterns(&self.patterns, &e.name))
            && (self.query.is_empty() || with_query(&self.query, |q| q.accepts(e)))
    }

    /// The hidden and system rules, on a name and its attributes alone.
    fn shown_by_attrs(&self, name: &str, attrs: u32) -> bool {
        let hidden = attrs & attrs::HIDDEN != 0;
        if !self.show_hidden && (hidden || (self.dot_hidden && name.starts_with('.'))) {
            return false;
        }
        if !self.show_system && attrs & attrs::SYSTEM != 0 && hidden {
            return false;
        }
        true
    }

    /// The parts of the filter that need only a name, whether it is a folder and its attributes: the hidden and system rules and
    /// the hide-by-name list. The query, the dialog patterns and the picks are not asked. For a list that is not made of entries
    /// (the desktop's), so it does not have to build one per file to be filtered.
    pub(crate) fn accepts_fields(&self, name: &str, is_dir: bool, attrs: u32) -> bool {
        self.shown_by_attrs(name, attrs) && (is_dir || self.hide_names.is_empty() || !matches_folded(&self.hide_names, name))
    }

    fn keeps(&self, e: &Entry, matches_type: impl FnOnce() -> bool) -> bool {
        if !self.shown_by_attrs(&e.name, e.attrs) {
            return false;
        }
        // Keep folders in reach and shortcuts that may lead to them (issue 1298).
        if !e.is_dir() && (self.folders_only
            || (!self.hide_names.is_empty() && matches_folded(&self.hide_names, &e.name))
            || (!self.patterns.is_empty() && &*e.ext != "lnk" && !matches_type()))
        {
            return false;
        }
        self.picks.keeps(e)
    }
}

/// [`Filter`] prepared once for matching many entries (see [`Filter::prepare`]).
pub struct PreparedFilter<'a> {
    filter: &'a Filter,
    query: Option<Query>,
    /// `filter.patterns`, folded; empty when there is none.
    patterns: Vec<String>,
    /// One of the patterns matches every name, worked out once here.
    patterns_match_all: bool,
}

impl PreparedFilter<'_> {
    pub fn accepts(&self, e: &Entry) -> bool {
        self.filter.keeps(e, || self.patterns_match_all || matches_folded(&self.patterns, &e.name))
            && self.query.as_ref().is_none_or(|q| q.accepts(e))
    }
}

/// A filter text taken apart once for all the names of a folder, not once per name.
struct Query {
    query: String,
    by_ext: Option<crate::namefilter::NameFilter>,
    /// Any of them finds a name; none finds every name.
    conds: Vec<Cond>,
}

enum Cond {
    Regex(regex::Regex),
    /// `*` / `?` patterns, folded.
    Patterns(Vec<String>, bool),
    /// Folded: see [`contains_folded`].
    Text(String),
}

impl Query {
    /// `;` separates conditions once a regular expression is among them (`re:`), so a regex can be combined with the `*` / `?`
    /// patterns and plain words (issue 1788). Without one the text is a single condition: a `;` in a name is still found.
    fn new(query: &str) -> Self {
        let by_ext = crate::namefilter::has_ext_word(query).then(|| crate::namefilter::parse(query));
        let text = by_ext.as_ref().map_or(query, |f| f.name.as_str());
        let has_regex = text.split(';').any(|p| p.trim_start().get(..3).is_some_and(|q| q.eq_ignore_ascii_case("re:")));
        let cond = |p: &str| match regex_query(p) {
            Some(re) => Cond::Regex(re),
            None if p.contains(['*', '?']) => { let ps: Vec<String> = folded_patterns(p).collect(); let all = ps.iter().any(|x| x == "*" || x == "*.*"); Cond::Patterns(ps, all) }
            // (folded once here, not once per name)
            None => Cond::Text(fold_case(p)),
        };
        let conds = if text.is_empty() {
            Vec::new()
        } else if has_regex {
            text.split(';').map(str::trim).filter(|p| !p.is_empty()).map(cond).collect()
        } else {
            vec![cond(text)]
        };
        Query { query: query.to_string(), by_ext, conds }
    }

    fn accepts(&self, e: &Entry) -> bool {
        // Check the real extension, then try both the real name and the local one.
        self.by_ext.as_ref().is_none_or(|f| f.ext_ok(&e.name))
            && (self.finds(&e.name) || e.label.as_deref().is_some_and(|label| self.finds(label)))
    }

    fn finds(&self, name: &str) -> bool {
        self.conds.is_empty() || self.conds.iter().any(|c| match c {
            Cond::Regex(re) => re.is_match(name),
            Cond::Patterns(p, all) => *all || matches_folded(p, name),
            Cond::Text(t) => contains_folded(name, t),
        })
    }
}

/// Runs `f` with the [`Query`] of `query`, kept per thread until the text changes.
fn with_query<R>(query: &str, f: impl FnOnce(&Query) -> R) -> R {
    thread_local! {
        static LAST: std::cell::RefCell<Option<Query>> = const { std::cell::RefCell::new(None) };
    }
    LAST.with(|last| {
        let mut last = last.borrow_mut();
        if last.as_ref().is_none_or(|q| q.query != query) {
            *last = Some(Query::new(query));
        }
        f(last.as_ref().unwrap())
    })
}

/// The patterns of a list the user wrote ("ZZZZZ*; *.tmp"), folded for [`Filter::hide_names`]. One that says nothing about the name
/// (`*`, `*.*`) is left out: it would empty every folder.
pub fn name_patterns(spec: &str) -> Vec<String> {
    folded_patterns(spec).filter(|p| p.chars().any(|c| !matches!(c, '*' | '?' | '.'))).collect()
}

fn folded_patterns(spec: &str) -> impl Iterator<Item = String> + '_ {
    spec.split(';').map(|p| fold_case(p.trim())).filter(|p| !p.is_empty())
}

/// [`matches_patterns`] with the patterns folded beforehand.
fn matches_folded(patterns: &[String], name: &str) -> bool {
    if patterns.iter().any(|p| p == "*" || p == "*.*") {
        return true;
    }
    with_folded(name, |s| patterns.iter().any(|p| {
        if let Some(suffix) = p.strip_prefix('*').filter(|tail| !tail.contains(['*', '?']) && !s.starts_with('*')) {
            return s.ends_with(suffix);
        }
        glob(p.chars(), s.chars())
    }))
}

/// Does `name` match one of the patterns of `spec` ("*.txt;*.md", "*.*", "rapor-??.pdf")?
/// Case-insensitive, like Windows.
pub fn matches_patterns(spec: &str, name: &str) -> bool {
    if spec.is_ascii() && name.is_ascii() {
        let lower = |b: u8| b.to_ascii_lowercase() as char;
        return spec.split(';').map(str::trim).filter(|p| !p.is_empty())
            .any(|p| p == "*" || p == "*.*" || glob(p.bytes().map(lower), name.bytes().map(lower)));
    }
    with_folded(name, |s| folded_patterns(spec).any(|p| p == "*" || p == "*.*" || glob(p.chars(), s.chars())))
}

/// Keep cursors after the last star so a retry needs no copy of the name or pattern.
fn glob(mut pattern: impl Iterator<Item = char> + Clone, mut name: impl Iterator<Item = char> + Clone) -> bool {
    let mut retry = None;
    let mut ch = name.next();
    while let Some(c) = ch {
        match pattern.next() {
            Some(p) if p == '?' || p == c => ch = name.next(),
            Some('*') => retry = Some((pattern.clone(), name.clone())),
            _ => {
                let Some((p, mark)) = &mut retry else { return false };
                pattern = p.clone();
                ch = mark.next();
                name = mark.clone();
            }
        }
    }
    pattern.all(|c| c == '*')
}

pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.is_ascii() && haystack.is_ascii() {
        let n = needle.as_bytes();
        haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
    } else {
        contains_folded(haystack, &fold_case(needle))
    }
}

/// [`contains_ignore_case`] for a needle that is folded already (`fold_case`), which a filter does once for all the names of a
/// folder. A name that is not plain ASCII is folded in a buffer kept per thread: typing in the filter box of a 100,000-file folder
/// with a Turkish letter in the text or in the names no longer allocates two strings per name per keystroke.
pub fn contains_folded(haystack: &str, folded_needle: &str) -> bool {
    if folded_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() {
        let n = folded_needle.as_bytes();
        return n.is_ascii() && haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    with_folded(haystack, |name| name.contains(folded_needle))
}

fn with_folded(s: &str, test: impl FnOnce(&str) -> bool) -> bool {
    thread_local! {
        static NAME: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }
    NAME.with(|buf| {
        let mut buf = buf.borrow_mut();
        fold_case_into(s, &mut buf);
        test(&buf)
    })
}

/// Lenient case and normalization folding for matching typed text against names: compose NFD to
/// NFC (macOS APFS/Finder hands out NFD for accented Latin and Arabic Hamza forms while keyboards
/// send NFC), lowercase, drop the combining dot `"İ".to_lowercase()` produces (so "işlem" finds
/// "İşlem"), strip Arabic Tashkeel/Tatweel (`\u{0640}`, `\u{064B}..=\u{065F}`, `\u{0670}`), map
/// Alef Wasla (`ٱ`) to bare Alef (`ا`), treat dotless `ı` as `i`, and the Greek final sigma
/// (`ς`) as `σ`: a name in capitals ends in `Σ`, which lowercases to `σ`, while the same word
/// typed in small letters ends in `ς`, so the two never met.
pub fn fold_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    fold_case_into(s, &mut out);
    out
}

/// [`fold_case`] into `out` (its old text goes), for a caller that folds many names with one buffer.
pub fn fold_case_into(s: &str, out: &mut String) {
    out.clear();
    if s.is_ascii() {
        out.push_str(s);
        out.make_ascii_lowercase();
    } else {
        fold_unicode(s, |c| out.push(c));
    }
}

// Write straight into the caller's String or Vec, even for a decomposed name from macOS.
fn fold_unicode(s: &str, push: impl FnMut(char)) {
    use unicode_normalization::{IsNormalized, UnicodeNormalization as _, is_nfc_quick};
    fn letters(input: impl Iterator<Item = char>, mut push: impl FnMut(char)) {
        for c in input {
            match c {
                '\u{307}' | '\u{0640}' | '\u{064B}'..='\u{065F}' | '\u{0670}' => {}
                'ı' | 'İ' => push('i'),
                'ς' => push('σ'),
                '\u{0671}' => push('ا'),
                _ if c.is_ascii() => push(c.to_ascii_lowercase()),
                _ => c.to_lowercase().for_each(&mut push),
            }
        }
    }
    if is_nfc_quick(s.chars()) == IsNormalized::Yes {
        letters(s.chars(), push);
    } else {
        letters(s.nfc(), push);
    }
}

/// [`fold_case`] plus the plain-letter spellings a search box accepts: the Turkish letters count
/// as their plain ones too (ş = s, ğ = g, ü = u, ö = o, ç = c, and the circumflexed â î û), as do
/// the other accented Latin letters, so "sarki" finds "Şarkı" and "cafe" finds "café" as people type on a
/// keyboard without them, the Arabic letters and digits people type for one another ("احمد"
/// finds "أحمد"), and fullwidth digits and Latin letters ("2026" finds "２０２６", "abc" finds "ＡＢＣ").
/// The folder filter keeps the stricter [`fold_case`] ("sek" does not find
/// "Şeker" there); every search surface folds through here so a name found in one search is found
/// in the others, Arabic vocalization and NFD names included.
pub fn fold_search(s: &str) -> String {
    // (plain ASCII, which most names are, has no letter to spell plainly: its folded case is all there is)
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    fold_unicode(s, |c| if !unseen_mark(c) { out.push(plain_letter(c)); });
    out
}

/// [`fold_search`] as the characters a matcher compares, with no text made in between: this runs for every name a search
/// walks past (measured on 200,000 names, plain ASCII: 205 ns a name before the searches shared one folding, 255 ns through a
/// text first, 28 ns this way; names with Turkish letters: 335, 590 and 470 ns).
pub fn fold_search_chars(s: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(s.len());
    fold_search_chars_into(s, &mut out);
    out
}

/// [`fold_search_chars`] into `out` (its old characters go, the space it has stays), for a caller that folds many names with one buffer.
pub fn fold_search_chars_into(s: &str, out: &mut Vec<char>) {
    out.clear();
    if s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase() as char));
    } else {
        fold_unicode(s, |c| if !unseen_mark(c) { out.push(plain_letter(c)); });
    }
}

/// The marks between letters that show nothing: the half-space (U+200C), which Persian is written with and without ("می‌خواهم",
/// "میخواهم"), the joiner, and the left-to-right and right-to-left marks a pasted name can carry.
fn unseen_mark(c: char) -> bool {
    matches!(c, '\u{200C}'..='\u{200F}')
}

/// A folded letter as the plain one a search accepts for it.
fn plain_letter(c: char) -> char {
    match c {
        'ş' => 's',
        'ğ' => 'g',
        'ü' | 'û' => 'u',
        'ö' => 'o',
        'ç' => 'c',
        'î' => 'i',
        // Arabic as people type it: the hamza or madda on a letter is mostly left out, and a final ة / ى is written ه / ي
        'أ' | 'إ' | 'آ' => 'ا',
        'ؤ' => 'و',
        'ة' => 'ه',
        // (U+06CC and U+06A9: the Persian keyboard's yeh and kaf, which look the same)
        'ى' | 'ئ' | '\u{06CC}' => 'ي',
        '\u{06A9}' => 'ك',
        // Arabic and Persian digits: "2026" finds "٢٠٢٦"
        '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
        '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
        // Fullwidth digits and Latin letters: "2026" finds "２０２６", "abc" finds "ＡＢＣ"
        '\u{FF10}'..='\u{FF19}' => char::from(b'0' + (c as u32 - 0xFF10) as u8),
        '\u{FF41}'..='\u{FF5A}' => char::from(b'a' + (c as u32 - 0xFF41) as u8),
        c if c.is_ascii() => c,
        // every other accented Latin letter by the one it is written on, as names sort: "cancion" found no "canción" (#8585)
        c => crate::sort::latin_base(c).unwrap_or(c),
    }
}

/// The row type-ahead ("find as you type") lands on: the next name, from `from`, whose folded
/// form starts with the folded `typed` text, wrapping at the end — the Windows list's rule
/// (`folder_view.rs` `on_typeahead`, issue 2347). `from` is where the search starts (the row
/// after the cursor for a fresh text, the cursor itself while one is being extended); the caller
/// knows its own buffer and decides. A name's leading dot is part of the name, on both sides,
/// so "o" finds `OrbStack` and ".o" finds `.orbstack`. `None` for an empty text or no match.
pub fn typeahead_row(names: &[impl AsRef<str>], typed: &str, from: usize) -> Option<usize> {
    let needle = fold_case(typed);
    let n = names.len();
    if needle.is_empty() || n == 0 {
        return None;
    }
    let start = from % n;
    (0..n).map(|k| (start + k) % n).find(|&i| {
        let name = names[i].as_ref();
        // An ASCII name folds to itself lowercased, so its start can be tested as it stands
        // instead of folding the whole name to look at its first letters. A name that is not
        // ASCII keeps the full folding, with its Turkish, sigma and normalization rules.
        if name.is_ascii() {
            needle.is_ascii() && name.len() >= needle.len() && name[..needle.len()].eq_ignore_ascii_case(&needle)
        } else {
            with_folded(name, |s| s.starts_with(&needle))
        }
    })
}

/// The regular expression of a filter text written as `re:<pattern>` (the prefix in any case),
/// for the filter of an open folder (issue 1788: it knew only a substring and the `*` / `?`
/// patterns). `None` for any other text, for an empty pattern and for one that does not compile:
/// the text is then read as it always was, so a half-typed expression still filters something
/// instead of hiding every name.
///
/// The expression is matched against the shown name without case, like the rest of the filter
/// (and Windows' own search box).
fn regex_query(text: &str) -> Option<regex::Regex> {
    let pattern = text.get(..3).filter(|p| p.eq_ignore_ascii_case("re:")).map(|_| text[3..].trim_start())?;
    if pattern.is_empty() {
        return None;
    }
    regex::RegexBuilder::new(pattern).case_insensitive(true).build().ok()
}

#[cfg(test)]
mod fold_tests {
    use super::*;

    #[test]
    fn turkish_matching() {
        assert!(contains_ignore_case("İşlem raporu.txt", "işlem"));
        assert!(contains_ignore_case("ılık.txt", "ilik"));
        assert!(contains_ignore_case("IMG_001.jpg", "ımg"));
        assert!(contains_ignore_case("Şeker.txt", "şek"));
        assert!(!contains_ignore_case("Şeker.txt", "sek"));
    }

    #[test]
    fn a_greek_name_is_found_however_its_last_sigma_is_written() {
        assert!(contains_ignore_case("ΟΔΟΣ.txt", "οδος"));
        assert!(contains_ignore_case("οδος.txt", "ΟΔΟΣ"));
        assert!(contains_ignore_case("Σίσυφος.txt", "ΣΊΣΥΦΟΣ"));
        assert!(!contains_ignore_case("ΟΔΟΣ.txt", "οδον"));
    }

    #[test]
    fn nfd_and_arabic_tashkeel_matching() {
        // NFD names from macOS Finder/Safari matched against NFC keyboard input
        assert!(contains_ignore_case("cafe\u{0301}.pdf", "café"));
        assert!(contains_ignore_case("go\u{0308}ru\u{0308}ntu\u{0308}.jpg", "görüntü"));
        assert!(contains_ignore_case("ت\u{0627}\u{0654}مين_المشروع.pdf", "تأمين"));
        // Vocalized (Tashkeel) and Kashida (Tatweel) Arabic filenames matched by plain query
        assert!(contains_ignore_case("بِسْمِ_اللَّهِ.pdf", "بسم الله".split_whitespace().next().unwrap()));
        assert!(contains_ignore_case("مُشْرُوعـنا.docx", "مشروعنا"));
        assert!(contains_ignore_case("ٱلْكِتَاب.pdf", "الكتاب"));
    }

    #[test]
    fn search_folding_matches_the_filter_and_plain_spellings() {
        // the Arabic name the folder filter finds by its plain spelling is found by search too
        assert!(fold_search("ٱلْكِتَاب.pdf").contains(&fold_search("الكتاب")));
        assert!(fold_search("مُشْرُوعـنا.docx").contains(&fold_search("مشروعنا")));
        // a decomposed name and a plain-spelling query meet in the middle
        assert!(fold_search("cafe\u{0301}.pdf").contains(&fold_search("cafe")));
        // the plain Turkish spellings search has always accepted stay accepted
        assert!(fold_search("Şarkı.mp3").contains(&fold_search("sarki")));
        assert!(fold_search("IŞIK.txt").contains(&fold_search("isik")));
        // while the folder filter itself stays strict
        assert!(!contains_ignore_case("Şeker.txt", "sek"));
        // the matcher's form is the same folding, letter for letter
        for name in ["Report (copy).DOCX", "Şarkı.mp3", "IŞIK.txt", "ٱلْكِتَاب.pdf", "cafe\u{0301}.pdf", ""] {
            assert_eq!(fold_search_chars(name).into_iter().collect::<String>(), fold_search(name), "{name:?}");
        }
    }

    #[test]
    fn folding_into_a_kept_buffer_gives_the_same_characters_every_time() {
        // one buffer, reused for a long name, a short one, then a long one again: no old characters
        // are left behind and the space it grew to is kept
        let mut out = vec!['x'; 64];
        let space = out.capacity();
        for name in ["Şarkı listesi.mp3", "IŞIK.txt", "ٱلْكِتَاب.pdf", "Report.DOCX", "cafe\u{0301}.pdf", ""] {
            fold_search_chars_into(name, &mut out);
            assert_eq!(out, fold_search_chars(name), "{name:?}");
            assert!(out.capacity() >= space, "{name:?}");
        }
    }

    #[test]
    fn search_finds_every_accented_latin_letter_by_its_plain_one() {
        // #8585: only a, e and the Turkish letters had a plain form
        for (typed, name) in [
            ("jalapeno", "Jalapeño.jpg"),
            ("cancion", "Canción.mp3"),
            ("sao paulo", "São Paulo.pdf"),
            ("hotel", "Hôtel.docx"),
            ("lodz", "Łódź.txt"),
            ("dvorak", "Dvořák.flac"),
            ("tromso", "Tromsø.gpx"),
            ("angstrom", "Ångström.txt"),
            ("tieng viet", "Tiếng Việt.docx"),
            // a name copied from a Mac has the mark as a character of its own
            ("jalapeno", "Jalapen\u{0303}o.jpg"),
        ] {
            assert!(fold_search(name).contains(&fold_search(typed)), "{typed} -> {name}");
            assert_eq!(fold_search_chars(name).into_iter().collect::<String>(), fold_search(name), "{name:?}");
        }
        // the folder filter stays strict
        assert!(!contains_ignore_case("Jalapeño.jpg", "jalapeno"));
    }

    #[test]
    fn search_does_not_need_the_marks_nobody_sees() {
        for (typed, name) in [
            // Persian with and without its half-space
            ("میخواهم", "می\u{200C}خواهم.txt"),
            ("می\u{200C}خواهم", "میخواهم.txt"),
            ("کتابها", "کتاب\u{200C}ها"),
            // direction marks that came along with a pasted name
            ("report 2026", "\u{200F}report\u{200E} 2026.pdf"),
        ] {
            assert!(fold_search(name).contains(&fold_search(typed)), "{typed} -> {name}");
            assert_eq!(fold_search_chars(name).into_iter().collect::<String>(), fold_search(name), "{name:?}");
        }
        // the organizing rules, which move files, fold with `fold_case` and still tell the two apart
        assert_ne!(fold_case("می\u{200C}خواهم"), fold_case("میخواهم"));
    }

    #[test]
    fn search_finds_arabic_names_as_people_type_them() {
        for (typed, name) in [
            ("احمد", "أحمد.pdf"),
            ("أحمد", "احمد.pdf"),
            ("ايصال الايجار", "إيصال الإيجار.pdf"),
            ("اخر", "آخر تقرير.docx"),
            ("مومن", "مؤمن.pdf"),
            ("سوال", "سؤال.docx"),
            ("رييس", "رئيس القسم.pdf"),
            // (the hamza as a mark of its own, as macOS stores it)
            ("مومن", "مو\u{0654}من.pdf"),
            ("فاتوره", "فاتورة.pdf"),
            ("مستشفي", "مستشفى.pdf"),
            // Arabic and Persian digits, typed either way
            ("2026", "تقرير ٢٠٢٦.pdf"),
            ("٢٠٢٦", "report 2026.pdf"),
            ("1405", "گزارش ۱۴۰۵.pdf"),
            // the Persian keyboard's kaf and yeh
            ("كتابي", "\u{06A9}تاب\u{06CC}.pdf"),
        ] {
            assert!(fold_search(name).contains(&fold_search(typed)), "{typed} -> {name}");
        }
        assert!(!fold_search("سعد.txt").contains(&fold_search("سعيد")));
        // the folder filter and the organizing rules, which move files, keep these letters apart
        assert!(!contains_ignore_case("أحمد.pdf", "احمد"));
        assert!(!contains_ignore_case("مؤمن.pdf", "مومن"));
        assert!(!matches_patterns("فاتوره*", "فاتورة.pdf"));
    }

    #[test]
    fn search_finds_fullwidth_digits_and_latin_letters_either_way() {
        for (typed, name) in [
            ("第1章", "第１章.pdf"),
            ("2026", "报告２０２６.docx"),
            ("abc", "ＡＢＣ报告.txt"),
            ("ABC", "ａｂｃ.txt"),
            ("２０２６", "report 2026.pdf"),
            ("ＡＢＣ", "abc.txt"),
            ("ａｂｃ", "ABC.txt"),
            ("第１章", "第１章.pdf"),
            ("ａｂｃ", "ＡＢＣ报告.txt"),
            ("２０２６第1章", "2026第１章.pdf"),
        ] {
            assert!(fold_search(name).contains(&fold_search(typed)), "{typed} should match {name}");
            assert_eq!(fold_search_chars(name).into_iter().collect::<String>(), fold_search(name), "{name:?}");
            let mut buf = Vec::new();
            fold_search_chars_into(name, &mut buf);
            assert_eq!(buf, fold_search_chars(name), "{name:?}");
        }
        assert_eq!(fold_search("０１２３４５６７８９"), "0123456789");
        assert_eq!(fold_search("ＡＢＣＤＥＦＧＨＩＪＫＬＭＮＯＰＱＲＳＴＵＶＷＸＹＺ"), "abcdefghijklmnopqrstuvwxyz");
        assert_eq!(fold_search("ａｂｃｄｅｆｇｈｉｊｋｌｍｎｏｐｑｒｓｔｕｖｗｘｙｚ"), "abcdefghijklmnopqrstuvwxyz");
        // fullwidth punctuation stays distinct, and the folder filter stays strict
        assert_eq!(fold_search("第一章：引言？"), "第一章：引言？");
        assert!(!contains_ignore_case("第１章.pdf", "第1章"));
        assert!(!contains_ignore_case("ＡＢＣ.txt", "abc"));
    }

    #[test]
    fn typeahead_finds_the_next_match() {
        // the reporter's folder (issue 2347): "o" from the top lands on OrbStack, not on the
        // lowercase dotfolder, whose leading dot is part of its name
        let names = [".orbstack", "OrbStack", "ote.txt", "Pictures"];
        assert_eq!(typeahead_row(&names, "o", 0), Some(1));
        assert_eq!(typeahead_row(&names, "O", 0), Some(1));
        // a fresh text starts after the cursor; an extending one at the cursor (the caller picks)
        assert_eq!(typeahead_row(&names, "o", 2), Some(2));
        assert_eq!(typeahead_row(&names, "o", 3), Some(1)); // wraps
        assert_eq!(typeahead_row(&names, "orb", 1), Some(1)); // stays on the match being extended
        assert_eq!(typeahead_row(&names, "orbsta", 1), Some(1)); // still a prefix of OrbStack
        assert_eq!(typeahead_row(&names, "orbsz", 1), None); // no name starts with this
        assert_eq!(typeahead_row(&names, ".o", 0), Some(0));
        assert_eq!(typeahead_row(&names, "z", 0), None);
        assert_eq!(typeahead_row(&names, "", 0), None);
        assert_eq!(typeahead_row(&[] as &[&str], "o", 0), None);
    }

    #[test]
    fn typeahead_folds_case_and_script() {
        let names = ["İşlem.txt", "ilik.txt", "cafe\u{0301}.pdf"];
        assert_eq!(typeahead_row(&names, "iş", 0), Some(0)); // Turkish dotted capital
        assert_eq!(typeahead_row(&names, "ıl", 0), Some(1)); // dotless ı matches the i of ilik
        assert_eq!(typeahead_row(&names, "café", 0), Some(2)); // composed needle, decomposed name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_parsing() {
        assert_eq!(&*Entry::new("a.TXT", EntryKind::File, 0, 0, 0, 0).ext, "txt");
        assert_eq!(&*Entry::new(".gitignore", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("noext", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("trailing.", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("dir.d", EntryKind::Dir, 0, 0, 0, 0).ext, "");
        assert_eq!(Entry::new("photo.jpeg", EntryKind::File, 0, 0, 0, 0).stem_len(), 5);
        // lower-casing changes byte length: must not underflow or split a char
        let e = Entry::new("x.İİİ", EntryKind::File, 0, 0, 0, 0);
        assert_eq!(&e.name[..e.stem_len()], "x");
        let k = Entry::new("a.\u{212A}", EntryKind::File, 0, 0, 0, 0);
        assert_eq!(&k.name[..k.stem_len()], "a");
    }

    #[test]
    fn every_extension_comes_back_lower_case_whatever_the_cache_holds() {
        // the slot cache folds ASCII case in its hash: a digit folds onto a letter there,
        // so these two must still come back as themselves, in either order
        for name in ["a.e1", "a.eq", "a.E1", "a.EQ", "a.e1"] {
            assert_eq!(&*Entry::new(name, EntryKind::File, 0, 0, 0, 0).ext, name[2..].to_lowercase());
        }
        // more distinct extensions than the slot cache holds, twice over, mixed case
        for round in 0..2 {
            for i in 0..1000 {
                let name = if round == 0 { format!("f.e{i}") } else { format!("f.E{i}") };
                assert_eq!(&*Entry::new(&name, EntryKind::File, 0, 0, 0, 0).ext, format!("e{i}"));
            }
        }
        // long extensions that share a suffix, and ones that lower-case to a different length
        assert_eq!(&*Entry::new("a.abcdefghij", EntryKind::File, 0, 0, 0, 0).ext, "abcdefghij");
        assert_eq!(&*Entry::new("a.xbcdefghij", EntryKind::File, 0, 0, 0, 0).ext, "xbcdefghij");
        assert_eq!(&*Entry::new("a.İ", EntryKind::File, 0, 0, 0, 0).ext, "i̇");
        assert_eq!(&*Entry::new("a.\u{212A}", EntryKind::File, 0, 0, 0, 0).ext, "k");
        assert_eq!(&*Entry::new("a.K", EntryKind::File, 0, 0, 0, 0).ext, "k");
        assert_eq!(&*Entry::new("folder", EntryKind::Dir, 0, 0, 0, 0).ext, "");
    }

    /// Issue 1298: an Open/Save dialog's type filter keeps shortcuts, which may lead to a folder (Windows' own dialog shows them);
    /// a folder picker still lists folders only.
    #[test]
    fn a_dialog_type_filter_keeps_shortcuts() {
        let link = Entry::new("Projeler.lnk", EntryKind::File, 0, 0, 0, 0);
        let other = Entry::new("a.rs", EntryKind::File, 0, 0, 0, 0);
        let f = Filter { patterns: "*.txt".into(), ..Default::default() };
        assert!(f.accepts(&link));
        assert!(!f.accepts(&other));
        let folders = Filter { folders_only: true, ..Default::default() };
        assert!(!folders.accepts(&link));
    }

    #[test]
    fn stars_retry_at_character_boundaries_and_question_marks_count_folded_letters() {
        for (pattern, name, expected) in [
            ("*ab*?x", "aAbaBCx", true), ("a**b?x", "aBx", false),
            ("*.md; C?F?.?XT", "Cafe\u{301}.txt", true), ("?é", "aéé", false),
            ("*界?界", "世界a界b界", true), ("??", "👋", false), ("?*", "", false),
            (" ; ", "abc", false), ("*.*", "", true),
        ] {
            let filter = Filter { patterns: pattern.into(), ..Default::default() };
            let entry = Entry::new(name, EntryKind::File, 0, 0, 0, 0);
            assert_eq!(filter.accepts(&entry), expected, "{pattern:?} / {name:?}");
            assert_eq!(filter.prepare().accepts(&entry), expected, "{pattern:?} / {name:?}");
        }
    }

    #[test]
    fn filter_hidden_and_query() {
        let hidden = Entry::new("h", EntryKind::File, 0, 0, 0, attrs::HIDDEN);
        let normal = Entry::new("Rapor.pdf", EntryKind::File, 0, 0, 0, 0);
        let f = Filter::default();
        assert!(!f.accepts(&hidden));
        assert!(f.accepts(&normal));
        assert!(matches_patterns("*.txt;*.MD", "Notlar.md") && !matches_patterns("*.txt", "a.rs") && matches_patterns("*.*", "README"));
        assert!(matches_patterns("rapor-??.pdf", "RAPOR-01.pdf") && !matches_patterns("rapor-??.pdf", "rapor-1.pdf"));
        let f = Filter { query: "rap".into(), show_hidden: true, ..Default::default() };
        assert!(f.accepts(&normal));
        assert!(!f.accepts(&hidden));
        assert!(contains_ignore_case("Çalışma", "çalış"));
        // the folded needle finds what contains_ignore_case finds, for every mix of ASCII and other letters
        for (h, n) in [
            ("İşlem raporu.txt", "işlem"), ("ılık.txt", "ilik"), ("IMG_001.jpg", "ımg"), ("Şeker.txt", "şek"), ("Şeker.txt", "sek"),
            ("cafe\u{0301}.pdf", "café"), ("مُشْرُوعـنا.docx", "مشروعنا"), ("Report.PDF", "port"), ("Report.PDF", "PORT"), ("Çalışma", "A"),
            ("ılık", "I"), ("abc", "\u{307}"), ("abc", "x"), ("", "a"), ("Rapor Şubat.PDF", "ş"), ("Rapor Şubat.PDF", "S"),
            ("abc", ""), ("", ""),
        ] {
            assert_eq!(contains_folded(h, &fold_case(n)), contains_ignore_case(h, n), "{h:?} / {n:?}");
        }
        assert!(contains_folded("abc", ""), "an empty needle finds everything");
        let mut buf = String::from("old");
        fold_case_into("ÇALIŞ", &mut buf);
        assert_eq!(buf, fold_case("ÇALIŞ"));
    }

    /// Issue 3794: decoy files of a security program, some with no attribute that says so.
    #[test]
    fn files_named_in_the_list_are_left_out_and_folders_never() {
        let f = Filter { show_hidden: true, show_system: true, hide_names: name_patterns(" ZZZZZ*.doc ;!!!!!*;; *; *.*;??"), ..Default::default() };
        assert_eq!(f.hide_names, ["zzzzz*.doc", "!!!!!*"], "a pattern for every name would empty the folder");
        let file = |n: &str| Entry::new(n, EntryKind::File, 0, 0, 0, 0);
        assert!(!f.accepts(&file("zzzzz1757762254.DOC")) && !f.accepts(&file("!!!!!776999041.doc")));
        assert!(f.accepts(&file("ZZZZZ.txt")) && f.accepts(&file("plan.doc")));
        assert!(f.accepts(&Entry::new("!!!!!folder", EntryKind::Dir, 0, 0, 0, 0)), "what is in a folder stays within reach");
    }

    /// A prepared filter (made once for a whole folder) answers exactly as `accepts` does for
    /// every kind of condition: hidden/system/dot flags, text, patterns, `ext:`, regex, dialog
    /// patterns and folders only, a localized label and a shortcut alike.
    #[test]
    fn a_prepared_filter_matches_accepts_for_every_kind_of_filter() {
        let mut labeled = Entry::new("Down", EntryKind::Dir, 0, 0, 0, 0);
        labeled.label = Some("İndirilenler".into());
        let entries = [
            Entry::new("Rapor Şubat.PDF", EntryKind::File, 0, 0, 0, 0),
            Entry::new("notes-1.txt", EntryKind::File, 0, 0, 0, 0),
            Entry::new("Çalışma.docx", EntryKind::File, 0, 0, 0, 0),
            Entry::new("IMG_000123.JPG", EntryKind::File, 0, 0, 0, 0),
            Entry::new("Projeler.lnk", EntryKind::File, 0, 0, 0, 0),
            Entry::new("hidden.txt", EntryKind::File, 0, 0, 0, attrs::HIDDEN),
            Entry::new("system.dat", EntryKind::File, 0, 0, 0, attrs::SYSTEM | attrs::HIDDEN),
            Entry::new(".dotfile", EntryKind::File, 0, 0, 0, 0),
            Entry::new("folder", EntryKind::Dir, 0, 0, 0, 0),
            labeled,
        ];
        let filters = [
            Filter::default(),
            Filter { show_hidden: true, show_system: true, dot_hidden: true, ..Default::default() },
            Filter { show_hidden: true, ..Default::default() },
            Filter { show_system: true, ..Default::default() },
            Filter { hide_names: name_patterns("rapor*;*.TXT"), ..Default::default() },
            Filter { query: "rapor".into(), ..Default::default() },
            Filter { query: "ŞUBAT".into(), ..Default::default() },
            Filter { query: "çalış".into(), ..Default::default() },
            Filter { query: "indir".into(), ..Default::default() },
            Filter { query: "İndir".into(), ..Default::default() },
            Filter { query: "*.pdf".into(), ..Default::default() },
            Filter { query: "rap?r*".into(), ..Default::default() },
            Filter { query: "ext:pdf".into(), ..Default::default() },
            Filter { query: "notes ext:txt".into(), ..Default::default() },
            Filter { query: r"re:^rapor-\d+\.pdf$".into(), ..Default::default() },
            Filter { query: r"re:^rapor.*;*.docx".into(), ..Default::default() },
            Filter { patterns: "*.txt;*.MD".into(), ..Default::default() },
            Filter { patterns: "*".into(), ..Default::default() },
            Filter { patterns: ";".into(), ..Default::default() },
            Filter { patterns: "*.txt".into(), folders_only: true, ..Default::default() },
            Filter { folders_only: true, ..Default::default() },
            Filter { picks: Picks { exts: ["pdf".to_string(), "jpg".into()].into(), ..Default::default() }, ..Default::default() },
            Filter { picks: Picks { since_ms: Some(1), ..Default::default() }, ..Default::default() },
            Filter { picks: Picks { sizes: vec![(1, 10)], ..Default::default() }, ..Default::default() },
            Filter { picks: Picks { exts: ["pdf".to_string()].into(), without_exts: true, ..Default::default() }, ..Default::default() },
            Filter { picks: Picks { without_folders: true, ..Default::default() }, ..Default::default() },
            Filter { picks: Picks { tagged: Some(Tagged::Names(std::sync::Arc::new(["notes-1.txt".to_string()].into()))), ..Default::default() }, ..Default::default() },
        ];
        for f in &filters {
            let plan = f.prepare();
            for e in &entries {
                assert_eq!(plan.accepts(e), f.accepts(e), "filter {f:?} entry {:?}", e.name);
            }
        }
    }

    /// The list goes through `filter_indices`: the strip's choices have to count there, not only in `accepts`.
    #[test]
    fn the_strips_choices_narrow_the_list_itself() {
        let entries = [
            Entry::new("old.wav", EntryKind::File, 5, 10, 0, 0),
            Entry::new("new.wav", EntryKind::File, 500, 90, 0, 0),
            Entry::new("new.png", EntryKind::File, 5, 90, 0, 0),
            Entry::new("folder", EntryKind::Dir, 0, 0, 0, 0),
        ];
        let kept = |picks: Picks| Filter { picks, ..Default::default() }.filter_indices(&entries, &[0, 1, 2, 3]);
        assert_eq!(kept(Picks::default()), [0, 1, 2, 3]);
        assert_eq!(kept(Picks { exts: ["wav".to_string()].into(), ..Default::default() }), [0, 1, 3]);
        assert_eq!(kept(Picks { since_ms: Some(50), ..Default::default() }), [1, 2, 3]);
        assert_eq!(kept(Picks { sizes: vec![(0, 100)], ..Default::default() }), [0, 2, 3]);
        assert_eq!(kept(Picks { exts: ["wav".to_string()].into(), without_exts: true, ..Default::default() }), [2, 3]);
        assert_eq!(kept(Picks { without_folders: true, ..Default::default() }), [0, 1, 2]);
        let tagged = Some(Tagged::Names(std::sync::Arc::new(["new.png".to_string()].into())));
        assert_eq!(kept(Picks { tagged: tagged.clone(), ..Default::default() }), [2, 3]);
        assert_eq!(kept(Picks { tagged, without_tagged: true, ..Default::default() }), [0, 1, 3]);
    }

    /// The tagged names are the set the strip made with `to_lowercase`, so a name is found
    /// however its capitals are written: plain lower case as it stands, capitals lowered in the
    /// kept buffer, and a final capital sigma as the `ς` `to_lowercase` writes, not `σ`.
    #[test]
    fn a_tagged_name_is_found_however_its_capitals_are_written() {
        let names = ["notes-1.txt", "img_000123.jpg", "çalışma.docx", "i̇şlem.txt", "οδος"];
        let tagged = Some(Tagged::Names(std::sync::Arc::new(names.iter().map(|n| n.to_string()).collect())));
        let f = Filter { picks: Picks { tagged, ..Default::default() }, ..Default::default() };
        for name in ["notes-1.txt", "Notes-1.TXT", "IMG_000123.JPG", "Çalışma.DOCX", "İŞLEM.TXT", "ΟΔΟΣ"] {
            assert!(f.accepts(&Entry::new(name, EntryKind::File, 0, 0, 0, 0)), "{name}");
        }
        for name in ["notes-2.txt", "IMG_000124.JPG", "ΟΔΟΣ.txt"] {
            assert!(!f.accepts(&Entry::new(name, EntryKind::File, 0, 0, 0, 0)), "{name}");
        }
    }

    /// Filtering a big list in parallel keeps the listing order and never differs from the
    /// one-by-one filter, including non-ASCII queries and names.
    #[test]
    fn filtering_indices_keeps_the_order_and_matches_accepts() {
        let mut entries = Vec::with_capacity(15_000);
        for i in 0..15_000 {
            let name = match i % 5 {
                0 => format!("Rapor Şubat {i}.PDF"),
                1 => format!("IMG_{i:06}.JPG"),
                2 => format!("notes-{}-{i}.txt", i * 7 % 997),
                3 => format!("Çalışma_{i}.docx"),
                _ => format!("Photo {i}.png"),
            };
            entries.push(Entry::new(&name, EntryKind::File, 0, 0, 0, 0));
        }
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        let base = Filter { show_hidden: true, show_system: true, ..Filter::default() };
        for query in ["ş", "rapor", "çalış", "IMG_00", "ext:pdf", "*.png", ""] {
            let f = Filter { query: query.into(), ..base.clone() };
            let fast = f.filter_indices(&entries, &all);
            let expected: Vec<u32> = all.iter().copied().filter(|&i| f.accepts(&entries[i as usize])).collect();
            assert_eq!(fast, expected, "query {query:?}");
        }
        let dialog = Filter { patterns: "*.pdf;*.png".into(), show_hidden: true, ..Filter::default() };
        let fast = dialog.filter_indices(&entries, &all);
        let expected: Vec<u32> = all.iter().copied().filter(|&i| dialog.accepts(&entries[i as usize])).collect();
        assert_eq!(fast, expected);
    }

    #[test]
    fn a_query_with_a_star_is_a_pattern() {
        let pdf = Entry::new("Rapor.PDF", EntryKind::File, 0, 0, 0, 0);
        let txt = Entry::new("pdf notes.txt", EntryKind::File, 0, 0, 0, 0);
        let f = Filter { query: "*.pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        let f = Filter { query: "rap?r*".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        // without one it stays "contains"
        let f = Filter { query: "pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && f.accepts(&txt));
        // an extension asked for, alone and beside a part of the name
        let f = Filter { query: "ext:pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        let f = Filter { query: "notes ext:txt,md".into(), ..Default::default() };
        assert!(f.accepts(&txt) && !f.accepts(&pdf));
        let f = Filter { query: "rapor ext:txt".into(), ..Default::default() };
        assert!(!f.accepts(&txt) && !f.accepts(&pdf));
    }

    #[test]
    #[ignore]
    fn view_cost_filter_of_100000_entries() {
        let names: Vec<String> = (0..100_000)
            .map(|i| match i % 5 {
                0 => format!("Rapor Şubat {i}.PDF"),
                1 => format!("IMG_{i:06}.JPG"),
                2 => format!("notes-{}-{i}.txt", i * 7 % 997),
                3 => format!("Çalışma_{i}.docx"),
                _ => format!("Photo {i}.png"),
            })
            .collect();
        let entries: Vec<Entry> = names.iter().map(|n| Entry::new(n, EntryKind::File, 0, 0, 0, 0)).collect();
        let all: Vec<u32> = (0..entries.len() as u32).collect();
        let base = Filter { show_hidden: true, show_system: true, ..Filter::default() };
        for q in ["ş", "rapor", "çalış", "IMG_00"] {
            let f = Filter { query: q.into(), ..base.clone() };
            let t = std::time::Instant::now();
            let kept: Vec<u32> = all.iter().copied().filter(|&i| f.accepts(&entries[i as usize])).collect();
            println!("filter {q:?} with accepts: {:?} ({} kept)", t.elapsed(), kept.len());
            let t = std::time::Instant::now();
            let kept = f.filter_indices(&entries, &all);
            println!("filter {q:?} with filter_indices: {:?} ({} kept)", t.elapsed(), kept.len());
        }
    }
}

#[cfg(test)]
mod regex_filter_tests {
    use super::*;

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 0, 0, 0, 0)
    }

    /// Issue 1788: `re:` in the filter is a regular expression, not text to find in the name.
    #[test]
    fn a_regex_after_re_is_matched_as_one() {
        let f = Filter { query: r"re:^rapor-\d+\.pdf$".into(), ..Default::default() };
        assert!(f.accepts(&file("rapor-12.pdf")));
        assert!(!f.accepts(&file("xrapor-12.pdf")), "the ^ is an anchor, not a character to find");
        assert!(!f.accepts(&file("rapor-x.pdf")));
        // the prefix is read in any case, and the expression ignores case like the rest of the filter
        assert!(Filter { query: "RE:^readme".into(), ..Default::default() }.accepts(&file("README.md")));
        // the words beside it still work: an extension asked for, with a regex for the name
        let g = Filter { query: "re:^a ext:pdf".into(), ..Default::default() };
        assert!(g.accepts(&file("a.pdf")) && !g.accepts(&file("a.txt")) && !g.accepts(&file("b.pdf")));
    }

    #[test]
    fn a_regex_and_a_pattern_can_be_asked_for_together() {
        let f = Filter { query: r"re:^rapor-\d+\.pdf$;*.md".into(), ..Default::default() };
        assert!(f.accepts(&file("rapor-12.pdf")), "the regex condition");
        assert!(f.accepts(&file("notes.md")), "the pattern beside it");
        assert!(!f.accepts(&file("notes.txt")));
    }

    #[test]
    fn an_empty_or_broken_expression_stays_plain_text() {
        // it does not compile: the text is looked for as it is, so what was typed is still seen
        assert!(Filter { query: "re:[".into(), ..Default::default() }.accepts(&file("re:[ notes.txt")));
        // an empty pattern is no regex either: "re:" is text like any other
        assert!(Filter { query: "re:".into(), ..Default::default() }.accepts(&file("re: notes.txt")));
        // a query without the prefix is filtered as it always was
        assert!(Filter { query: "notes".into(), ..Default::default() }.accepts(&file("my notes.txt")));
    }

    #[test]
    fn each_new_filter_text_is_matched_as_itself() {
        // a session types many expressions: every key of one makes a new one
        for i in 0..100 {
            let f = Filter { query: format!("re:^n{i}$"), ..Default::default() };
            assert!(f.accepts(&file(&format!("N{i}"))) && !f.accepts(&file(&format!("n{i}x"))), "{i}");
        }
        let names = ["Rapor-12.PDF", "notes.md", "işlem.txt", "a;b.txt"];
        let kept = |q: &str| names.iter().map(|n| Filter { query: q.into(), ..Default::default() }.accepts(&file(n))).collect::<Vec<_>>();
        assert_eq!(kept("*.pdf"), [true, false, false, false]);
        assert_eq!(kept("r?por*"), [true, false, false, false]);
        assert_eq!(kept("İŞ*.TXT"), [false, false, true, false]);
        assert_eq!(kept("*.md;*.txt"), [false, true, true, true]);
        assert_eq!(kept("a;b"), [false, false, false, true]);
        assert_eq!(kept("re:^n;*.pdf"), [true, true, false, false]);
        assert_eq!(kept("*.pdf"), [true, false, false, false]);
        assert_eq!(kept("ext:txt"), [false, false, true, true]);
        assert_eq!(kept("*"), [true, true, true, true]);
    }
}

/// A cheap hasher for the extension map below (FxHash-style rotate and multiply). The keys are
/// a local folder's extensions and the map is capped, so SipHash's hash-flooding resistance
/// buys nothing here; it was most of the per-entry lookup cost.
#[derive(Default)]
struct ExtHasher(u64);

impl ExtHasher {
    fn add(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for ExtHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            self.add(u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")));
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            self.add(u32::from_le_bytes(bytes[..4].try_into().expect("4 bytes")) as u64);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            self.add(b as u64);
        }
    }
    fn write_u8(&mut self, n: u8) {
        self.add(n as u64);
    }
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
}

/// One `Arc` per extension and listing thread instead of one per entry: a folder of 100,000
/// photos holds a handful of different extensions, each then counted, not copied.
///
/// A 128-slot direct-mapped cache sits in front of the capped map: the handful of extensions a
/// folder actually holds hit one slot compare (ASCII case folded in the hash and the compare,
/// so `.JPG` allocates nothing), and the map still holds the long tail (hashes, numbered
/// parts), so a folder with more distinct extensions than slots does not allocate per entry.
/// A slot is only filled while empty, never replaced: replacing on collision made
/// distinct-heavy folders thrash the slots (measured slower than the map alone), while
/// first-come slots keep the common extensions and let the rest fall through to the map.
/// The map returns the same `Arc` as before, so identity is unchanged while it holds the key.
fn shared_ext(raw: &str) -> Arc<str> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    type ExtMap = HashMap<Box<str>, Arc<str>, std::hash::BuildHasherDefault<ExtHasher>>;
    // folders and extensionless files are the commonest case of all: one shared empty `Arc`,
    // no lookup (the map's empty-key lookup was by far its slowest)
    if raw.is_empty() {
        static EMPTY: std::sync::OnceLock<Arc<str>> = std::sync::OnceLock::new();
        return EMPTY.get_or_init(|| "".into()).clone();
    }
    thread_local! {
        static EXTS: RefCell<([Option<Arc<str>>; 128], ExtMap)> =
            RefCell::new((std::array::from_fn(|_| None), ExtMap::default()));
    }
    // pack the bytes (ASCII case folded) into one word for the slot; the fold is hash-only,
    // the compare below is exact, so a digit folding onto a letter can only cost a collision
    let mut ascii = true;
    let mut word = raw.len() as u64;
    for &b in raw.as_bytes() {
        ascii &= b < 128;
        word = (word << 8) | (b | 0x20) as u64;
    }
    let lower;
    let key: Option<&str> = if ascii {
        None
    } else {
        lower = raw.to_lowercase();
        word = lower.len() as u64;
        for &b in lower.as_bytes() {
            word = (word << 8) | b as u64;
        }
        Some(&lower)
    };
    let slot = ((word.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 57) & 127) as usize;
    EXTS.with(|m| {
        let mut m = m.borrow_mut();
        if let Some(a) = &m.0[slot] {
            let hit = match key {
                Some(k) => a.len() == k.len() && &**a == k,
                None => a.len() == raw.len() && a.eq_ignore_ascii_case(raw),
            };
            if hit {
                return a.clone();
            }
        }
        let owned;
        let key: &str = match key {
            Some(k) => k,
            None if raw.bytes().any(|b| b.is_ascii_uppercase()) => {
                owned = raw.to_ascii_lowercase();
                &owned
            }
            None => raw,
        };
        if let Some(a) = m.1.get(key) {
            let a = a.clone();
            if m.0[slot].is_none() {
                m.0[slot] = Some(a.clone());
            }
            return a;
        }
        let a: Arc<str> = key.into();
        // long-tail extensions must not grow the map without bound
        if m.1.len() < 4096 {
            m.1.insert(key.into(), a.clone());
        }
        if m.0[slot].is_none() {
            m.0[slot] = Some(a.clone());
        }
        a
    })
}
