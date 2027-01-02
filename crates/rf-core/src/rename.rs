//! Bulk rename: pure name computation + validation (no I/O).
//!
//! [`compute`] maps every input name to its new name (or a [`RenameError`]); duplicates between
//! the new names, collisions with sibling files that are not part of the batch, Windows-invalid
//! characters, reserved device names and empty names are all reported per item.
//! [`plan`] turns the result into a swap-safe sequence of renames.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use regex::RegexBuilder;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameItem {
    pub name: String,
    pub is_dir: bool,
    /// Modified time, ms since the Unix epoch (used by `{date}`).
    pub modified_ms: i64,
    /// Created time, ms since the Unix epoch (used by `{created}`; 0 when unknown).
    pub created_ms: i64,
}

impl RenameItem {
    pub fn new(name: impl Into<String>, is_dir: bool, modified_ms: i64) -> Self {
        Self { name: name.into(), is_dir, modified_ms, created_ms: 0 }
    }

    /// The item with its creation time (for `{created}`).
    pub fn with_created(mut self, created_ms: i64) -> Self {
        self.created_ms = created_ms;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseKind {
    Lower,
    Upper,
    Title,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    FindReplace { find: String, replace: String, case_insensitive: bool, regex: bool },
    /// `{n}` / `{n:03}` counter, `{name}` stem, `{ext}` (no dot), `{date}` modified, `{created}` created, `{today}` (YYYY-MM-DD).
    Pattern { pattern: String, start: i64, step: i64 },
    Case(CaseKind),
    PrefixSuffix { prefix: String, suffix: String },
    /// A name typed for each item, in the items' order; `None` for one that stays (issue 7318).
    Names(Vec<Option<String>>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameSpec {
    pub mode: Mode,
    /// Apply the mode to the whole name (including the extension) instead of the stem only.
    pub include_ext: bool,
    /// Lowercase names of sibling entries that are NOT part of the batch (collision check,
    /// case-insensitive). Built once where the siblings are read ([`RenameSpec::existing_set`])
    /// and shared, so a recompute on every keystroke neither clones nor re-lowercases them.
    pub existing: Arc<HashSet<String>>,
}

impl RenameSpec {
    pub fn new(mode: Mode) -> Self {
        Self { mode, include_ext: false, existing: Arc::default() }
    }

    /// The sibling names of [`RenameSpec::existing`], lowercased for the collision check.
    pub fn existing_set(names: impl IntoIterator<Item = impl AsRef<str>>) -> Arc<HashSet<String>> {
        Arc::new(names.into_iter().map(|n| n.as_ref().to_lowercase()).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameError {
    Empty,
    InvalidChars,
    TrailingDotSpace,
    Reserved,
    TooLong,
    Duplicate,
    Exists,
    BadRegex(String),
}

// Written by hand, not with thiserror, so that each text goes through the user's language (issue 1225).
impl std::fmt::Display for RenameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use crate::tr::tr;
        match self {
            RenameError::Empty => f.write_str(tr("Ad boş olamaz")),
            RenameError::InvalidChars => f.write_str(tr("Geçersiz karakter: < > : \" / \\ | ? * veya denetim karakteri")),
            RenameError::TrailingDotSpace => f.write_str(tr("Ad nokta veya boşlukla bitemez")),
            RenameError::Reserved => f.write_str(tr("Ayrılmış Windows adı")),
            RenameError::TooLong => f.write_str(tr("Ad çok uzun")),
            RenameError::Duplicate => f.write_str(tr("Aynı ada çıkan başka bir öğe var")),
            RenameError::Exists => f.write_str(tr("Klasörde bu ada sahip başka bir öğe var")),
            RenameError::BadRegex(e) => f.write_str(&tr("Geçersiz düzenli ifade: {error}").replace("{error}", e)),
        }
    }
}

impl std::error::Error for RenameError {}

/// (stem, ext-with-dot). A leading dot alone (".gitignore") is not an extension.
pub fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// The first of "name (2).ext", "name (3).ext" ... that `taken` does not know, for a rename to a name that another item has. A
/// folder's number comes at its end, and a long name is shortened so that the number fits. `None` when they are all taken.
pub fn free_name(name: &str, is_dir: bool, taken: impl Fn(&str) -> bool) -> Option<String> {
    let (stem, ext) = split_ext(name, is_dir);
    // The shortened stem only changes when the room for it does (the number gaining a digit),
    // so it is kept between candidates instead of being collected again for each one.
    let mut shortened: Option<(usize, String)> = None;
    (2..10_000u32).find_map(|n| {
        let tail = format!(" ({n}){ext}");
        let tail_units = tail.encode_utf16().count();
        if tail_units > 255 {
            return None;
        }
        let room = 255 - tail_units;
        if shortened.as_ref().map(|(r, _)| *r) != Some(room) {
            let mut left = room;
            let short: String = stem
                .chars()
                .take_while(|c| {
                    let fits = left.checked_sub(c.len_utf16());
                    left = fits.unwrap_or(0);
                    fits.is_some()
                })
                .collect();
            shortened = Some((room, short.trim_end().to_string()));
        }
        let candidate = format!("{}{tail}", shortened.as_ref().unwrap().1);
        (!taken(&candidate)).then_some(candidate)
    })
}

/// Extensions Windows Explorer marks `NeverShowExt` (shortcuts).
pub const SHORTCUT_EXTENSIONS: [&str; 4] = ["lnk", "url", "pif", "appref-ms"];

/// Whether `ext` (with or without a leading dot) is a shortcut extension.
pub fn is_shortcut_ext(ext: &str) -> bool {
    let ext = ext.strip_prefix('.').unwrap_or(ext);
    SHORTCUT_EXTENSIONS.iter().any(|s| ext.eq_ignore_ascii_case(s))
}

/// Whether `name` ends in a shortcut extension (leading-dot-only names like `".lnk"` are false).
pub fn has_shortcut_ext(name: &str) -> bool {
    let (_, ext) = split_ext(name, false);
    is_shortcut_ext(ext)
}

fn title_case(s: &str) -> String {
    crate::sort::title(s)
}

fn format_date(ms: i64) -> String {
    use chrono::{DateTime, Local};
    // 0 is an unknown time (a creation time the system does not give), not 1 January 1970
    if ms == 0 {
        return String::new();
    }
    DateTime::from_timestamp_millis(ms)
        .map(|d| d.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Expands `{token}` placeholders in `pattern`: `lookup` gives the text for a token, or `None`
/// to keep `{token}` as it is (a typo then shows in the result instead of vanishing). A brace
/// that is never closed is kept too. The bulk rename and the folder organizer both expand
/// their templates with this, each with its own set of tokens.
pub fn expand_template(pattern: &str, mut lookup: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let tok = &after[..close];
        match lookup(tok) {
            Some(text) => out.push_str(&text),
            None => {
                out.push('{');
                out.push_str(tok);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// The dates a pattern can take (YYYY-MM-DD): modified, created and today (issue 435).
struct Dates {
    modified: String,
    created: String,
    today: String,
}

/// What a pattern asks for, worked out once for a whole compute: which dates it uses and
/// today's text. A date many items share is formatted once and kept by its timestamp.
struct Pattern {
    uses_modified: bool,
    uses_created: bool,
    today: String,
    dates: HashMap<i64, String>,
}

impl Pattern {
    fn prepare(pattern: &str) -> Self {
        Self {
            uses_modified: pattern.contains("{date}"),
            uses_created: pattern.contains("{created}"),
            today: if pattern.contains("{today}") { chrono::Local::now().format("%Y-%m-%d").to_string() } else { String::new() },
            dates: HashMap::new(),
        }
    }

    fn date(&mut self, ms: i64) -> &str {
        self.dates.entry(ms).or_insert_with(|| format_date(ms))
    }
}

/// Expands `{n}`, `{n:03}`, `{name}`, `{ext}`, `{date}`, `{created}`, `{today}`; unknown braces are kept literally.
fn expand_pattern(pattern: &str, n: i64, stem: &str, ext: &str, item: &RenameItem, prepared: &mut Pattern) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(pattern.len() + stem.len() + 16);
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let tok = &after[..close];
        match tok {
            "name" => out.push_str(stem),
            "ext" => out.push_str(ext.trim_start_matches('.')),
            "date" if prepared.uses_modified => out.push_str(prepared.date(item.modified_ms)),
            "created" if prepared.uses_created => out.push_str(prepared.date(item.created_ms)),
            "today" => out.push_str(&prepared.today),
            "n" => {
                let _ = write!(out, "{n}");
            }
            t if t.starts_with("n:") => match t[2..].parse::<usize>() {
                Ok(w) => {
                    let _ = write!(out, "{n:0w$}", w = w.min(32));
                }
                Err(_) => {
                    out.push('{');
                    out.push_str(tok);
                    out.push('}');
                }
            },
            _ => {
                out.push('{');
                out.push_str(tok);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

// CONIN$/CONOUT$ and COM/LPT with a superscript ¹, ² or ³ are device names too, as archive
// extraction already treats them in rf-archive's windows_safe().
const RESERVED: [&str; 32] = [
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹",
    "LPT²", "LPT³",
];

/// Whether Windows keeps this name for a device (CON, NUL, COM1, `COM¹`...), whatever comes after its first dot.
pub fn is_device_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("").trim_end();
    // Nearly every name is longer than any reserved name or starts with the wrong letters, and
    // uppercasing it into a new string to find that out was an allocation per validated name.
    // A name that is not ASCII keeps the old way: "conın$" uppercases to a reserved name.
    if base.is_ascii() {
        (3..=7).contains(&base.len()) && RESERVED.iter().any(|r| base.eq_ignore_ascii_case(r))
    } else {
        RESERVED.contains(&base.to_uppercase().as_str())
    }
}

/// Validates a single file name against Windows rules.
/// File Explorer's rule for several items renamed to one name (discussion 1214): when every new name is the same, they become
/// "name (1)", "name (2)", ... in order. The number goes before a file's extension ("photo (2).jpg") but after a folder's whole
/// name ("Release 1.2 (2)"). `is_dir` takes the item's index in the selection. `None` when the names differ (a pattern
/// made them different already) or there is only one. `taken` says whether a name is used by another item of the folder (compared
/// without case); such a number is skipped, as Explorer skips it. `number` writes the number as Settings has it (issue 5754).
pub fn number_same_names(names: &[String], is_dir: impl Fn(usize) -> bool, number: impl Fn(u32) -> String, taken: impl Fn(&str) -> bool) -> Option<Vec<String>> {
    if names.len() < 2 || names[0].is_empty() {
        return None;
    }
    // The first name is lowercased once, not once per name beside it; two ASCII names are
    // compared without case and without allocating. A name that is not ASCII keeps the old
    // lowercasing, so a Kelvin sign still counts as the letter it lowercases to.
    let first_lower = names[0].to_lowercase();
    let same = |n: &String| {
        if n.is_ascii() && names[0].is_ascii() {
            n.eq_ignore_ascii_case(&names[0])
        } else {
            n.to_lowercase() == first_lower
        }
    };
    if names.iter().any(|n| !same(n)) {
        return None;
    }
    let mut out = Vec::with_capacity(names.len());
    let mut n = 1u32;
    // The shortened stem for each kind (a folder's number goes after its whole name), kept
    // while the room for it stays the same; see free_name.
    let mut shortened: [Option<(usize, String)>; 2] = [None, None];
    while out.len() < names.len() {
        // A taken number advances the counter, but the same item still needs a name.
        let dir = is_dir(out.len());
        let (stem, ext) = split_ext(&names[0], dir);
        let tail = format!("{}{ext}", number(n));
        // The number and extension alone can pass the limit, as in free_name; no stem
        // shortening can save that, so there is no numbered name to give.
        let tail_units = tail.encode_utf16().count();
        if tail_units > 255 {
            return None;
        }
        // A long name is shortened so that the number fits, as in free_name: a name at the
        // 255-unit limit otherwise gained a number it could not keep and the rename was refused.
        let room = 255 - tail_units;
        let slot = &mut shortened[dir as usize];
        if slot.as_ref().map(|(r, _)| *r) != Some(room) {
            let mut left = room;
            let short: String = stem
                .chars()
                .take_while(|c| {
                    let fits = left.checked_sub(c.len_utf16());
                    left = fits.unwrap_or(0);
                    fits.is_some()
                })
                .collect();
            *slot = Some((room, short.trim_end().to_string()));
        }
        let candidate = format!("{}{tail}", slot.as_ref().unwrap().1);
        n += 1;
        if !taken(&candidate) {
            out.push(candidate);
        }
    }
    Some(out)
}

pub fn validate(name: &str) -> Result<(), RenameError> {
    if name.trim().is_empty() {
        return Err(RenameError::Empty);
    }
    if name.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 32) {
        return Err(RenameError::InvalidChars);
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(RenameError::TrailingDotSpace);
    }
    if is_device_name(name) {
        return Err(RenameError::Reserved);
    }
    // Windows counts a name in UTF-16 units, not characters: 128 emoji are 256 units and cannot be made.
    if name.encode_utf16().count() > 255 {
        return Err(RenameError::TooLong);
    }
    Ok(())
}

/// The Find/Replace pattern, built once for all the items (not per item: with thousands of
/// files selected that was a regex build per file per keystroke).
fn find_regex(spec: &RenameSpec) -> Option<Result<regex::Regex, RenameError>> {
    let Mode::FindReplace { find, case_insensitive, regex, .. } = &spec.mode else { return None };
    if find.is_empty() {
        return None;
    }
    let pat = if *regex { find.clone() } else { regex::escape(find) };
    Some(RegexBuilder::new(&pat).case_insensitive(*case_insensitive).build().map_err(|e| RenameError::BadRegex(e.to_string().lines().last().unwrap_or("").trim().to_string())))
}

/// `replace` with every `$1` written as `${1}`, for a pattern of `groups` groups (the whole match, `$0`, counted).
///
/// WHY: the regex crate takes all the letters, digits and `_` after a `$` as the group's name, so `$1_new` asked for a group called
/// "1_new", and what group 1 had found was dropped from the file's name. Here the number ends with its digits, as in other editors:
/// the longest one that is a group (`$10` with one group is group 1 and a "0"). A number no group has stays as it was typed.
fn numbered_groups(replace: &str, groups: usize) -> String {
    let mut out = String::with_capacity(replace.len() + 8);
    let mut rest = replace;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            // `$$`, `${name}` and `$name` are left to the crate, each taken whole: no group starts inside them. A brace that is never
            // closed is text, and must not find the `}` of a number written after it.
            let whole = match rest.as_bytes().first() {
                Some(b'$') => 1,
                Some(b'{') => rest.find('}').map_or(0, |end| end + 1),
                _ => 0,
            };
            out.push_str(if whole == 0 && rest.starts_with('{') { "$$" } else { "$" });
            out.push_str(&rest[..whole]);
            rest = &rest[whole..];
        } else if let Some(n) = (1..=digits).rev().find(|&n| rest[..n].parse::<usize>().is_ok_and(|g| g < groups)) {
            out.push_str("${");
            out.push_str(&rest[..n]);
            out.push('}');
            rest = &rest[n..];
        } else {
            out.push_str("$$");
        }
    }
    out.push_str(rest);
    out
}

fn transform(item: &RenameItem, idx: usize, spec: &RenameSpec, re: Option<&Result<regex::Regex, RenameError>>, numbered: Option<&str>, prepared: &mut Pattern) -> Result<String, RenameError> {
    let (stem, ext) = split_ext(&item.name, item.is_dir);
    let (target, tail): (&str, &str) = if spec.include_ext { (&item.name, "") } else { (stem, ext) };
    let body = match &spec.mode {
        Mode::FindReplace { replace, regex, .. } => {
            if let Some(re) = re {
                let re = re.as_ref().map_err(Clone::clone)?;
                if *regex {
                    re.replace_all(target, numbered.unwrap_or(replace)).into_owned()
                } else {
                    re.replace_all(target, regex::NoExpand(replace.as_str())).into_owned()
                }
            } else {
                target.to_string()
            }
        }
        Mode::Pattern { pattern, start, step } => {
            let n = start.saturating_add(step.saturating_mul(idx as i64));
            let name_tok = if spec.include_ext { item.name.as_str() } else { stem };
            expand_pattern(pattern, n, name_tok, ext, item, prepared)
        }
        Mode::Case(k) => {
            // The extension (when included) is never cased with locale rules: ".AVI" must
            // become ".avi", not ".avı".
            let (words, ext_part) = if spec.include_ext { split_ext(target, item.is_dir) } else { (target, "") };
            let words = match k {
                CaseKind::Lower => crate::sort::lower(words),
                CaseKind::Upper => crate::sort::upper(words),
                CaseKind::Title => title_case(words),
            };
            let ext_part = match k {
                CaseKind::Upper => ext_part.to_ascii_uppercase(),
                _ => ext_part.to_ascii_lowercase(),
            };
            format!("{words}{ext_part}")
        }
        Mode::PrefixSuffix { prefix, suffix } => format!("{prefix}{target}{suffix}"),
        Mode::Names(names) => names.get(idx).and_then(|n| n.as_deref()).unwrap_or(target).to_string(),
    };
    Ok(format!("{body}{tail}"))
}

/// Computes new names. The result has the same length/order as `items`; an unchanged name is `Ok(old)`.
pub fn compute(items: &[RenameItem], spec: &RenameSpec) -> Vec<Result<String, RenameError>> {
    let re = find_regex(spec);
    // The replacement text with its group numbers written out depends only on the replacement
    // and the capture count, so it is worked out once here, not once per item per keystroke.
    let numbered = match (&spec.mode, &re) {
        (Mode::FindReplace { replace, regex: true, .. }, Some(Ok(re))) => Some(numbered_groups(replace, re.captures_len())),
        _ => None,
    };
    // The pattern's dates are prepared once for the whole compute, not scanned for and
    // formatted again per item per keystroke; today is also one day for the whole batch.
    let mut prepared = match &spec.mode {
        Mode::Pattern { pattern, .. } => Pattern::prepare(pattern),
        _ => Pattern { uses_modified: false, uses_created: false, today: String::new(), dates: HashMap::new() },
    };
    let mut out: Vec<Result<String, RenameError>> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let n = transform(it, i, spec, re.as_ref(), numbered.as_deref(), &mut prepared)?;
            // (a name that stays needs no permission: "2026-12-27 12:30.png" is an ordinary one on Linux, and one such file among the
            // selected ones stopped the whole rename)
            if n != it.name {
                validate(&n)?;
            }
            Ok(n)
        })
        .collect();

    // One lowercase key per new name, borrowed by the checks below: lowercasing again in each
    // of them (and every sibling name) was most of a recompute, which runs on every keystroke.
    let keys: Vec<Option<String>> = out.iter().map(|r| r.as_ref().ok().map(|n| n.to_lowercase())).collect();
    let mut count: HashMap<&str, usize> = HashMap::with_capacity(keys.len());
    for k in keys.iter().flatten() {
        *count.entry(k.as_str()).or_default() += 1;
    }
    // (names that only stay are side by side already: "Makefile" and "makefile" on Linux, where they stopped the whole rename)
    let moving: HashSet<&str> = items
        .iter()
        .zip(&out)
        .zip(&keys)
        .filter_map(|((it, r), k)| match (r, k) {
            (Ok(n), Some(k)) if *n != it.name => Some(k.as_str()),
            _ => None,
        })
        .collect();
    for (r, k) in out.iter_mut().zip(&keys) {
        if let Some(k) = k {
            if !moving.contains(k.as_str()) {
                continue;
            }
            if count.get(k.as_str()).copied().unwrap_or(0) > 1 {
                *r = Err(RenameError::Duplicate);
            } else if spec.existing.contains(k.as_str()) {
                *r = Err(RenameError::Exists);
            }
        }
    }
    out
}

/// One rename inside a single folder (names only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub from: String,
    pub to: String,
}

/// Turns `(old, new)` pairs into an ordered, swap-safe list of renames. Every pair whose target
/// equals another batch member's current name goes through a temporary name (`tmp(i)`, which must
/// not exist in the folder): first all moves-out, then the plain moves, then all moves-in.
/// Unchanged pairs are skipped; case-only renames go direct.
pub fn plan(pairs: &[(String, String)], tmp: impl Fn(usize) -> String) -> Vec<Step> {
    let changed: Vec<(usize, &(String, String))> = pairs.iter().enumerate().filter(|(_, (a, b))| a != b).collect();
    // Each name is lowercased once and the lowered pair is carried through the checks below:
    // lowercasing the old and new name again per pair was up to three allocations a pair.
    let lowered: Vec<(String, String)> = changed.iter().map(|(_, (a, b))| (a.to_lowercase(), b.to_lowercase())).collect();
    let olds: HashSet<&str> = lowered.iter().map(|(a, _)| a.as_str()).collect();
    let (mut out, mut direct, mut back) = (Vec::new(), Vec::new(), Vec::new());
    for ((i, (old, new)), (old_lower, new_lower)) in changed.into_iter().zip(&lowered) {
        if old_lower != new_lower && olds.contains(new_lower.as_str()) {
            let t = tmp(i);
            out.push(Step { from: old.clone(), to: t.clone() });
            back.push(Step { from: t, to: new.clone() });
        } else {
            direct.push(Step { from: old.clone(), to: new.clone() });
        }
    }
    out.extend(direct);
    out.extend(back);
    out
}

/// A name typed or pasted with characters Windows does not allow, made into one it does, the way a person would have written it:
/// a colon becomes " - " ("Episode 1: The Beginning" is "Episode 1 - The Beginning"), a slash, a backslash and a bar become "-" (so
/// "1/2" stays readable as "1-2" instead of turning into "12"), a double quote becomes a single one, and `* ? < >` and control
/// characters go, with the second of two spaces that only meet because of it. Spaces typed one after another stay, as in File
/// Explorer (issue 6318). The spaces and dots Windows takes off a name's end go too, as do the spaces in front of the extension
/// ("doc2   .docx" is "doc2.docx", as File Explorer makes it: a name pasted from a page or a mail often brings them). A name that
/// is fine is given back as it is.
///
/// Issue 370: a single such character made the rename fail, and what had been typed was lost. Explorer only says the name is wrong.
pub fn tidy_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 8);
    // a character was just taken out or a colon spelled out: a space now would stand beside one it was not typed beside
    let mut joined = false;
    for c in name.chars() {
        if c == ' ' && joined && out.ends_with(' ') {
            joined = false;
            continue;
        }
        joined = matches!(c, ':' | '*' | '?' | '<' | '>') || (c as u32) < 0x20;
        match c {
            ':' => out.push_str(if out.ends_with(' ') { "- " } else { " - " }),
            '/' | '\\' | '|' => out.push('-'),
            '"' => out.push('\''),
            '*' | '?' | '<' | '>' => {}
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    let name = out.trim_start().trim_end_matches([' ', '.']);
    // (only before the last dot, and not when nothing else is in front of it: " .gitignore" lost its space above already)
    match name.rfind('.') {
        Some(dot) if name[..dot].ends_with(' ') && !name[..dot].trim_end().is_empty() => format!("{}{}", name[..dot].trim_end(), &name[dot..]),
        _ => name.to_string(),
    }
}

// ------------------------------------------------------------------ several names edited in place at once (issue 435)

/// One edit of the leading name box while several items are renamed in place: of the text before it, `front` characters at the start
/// and `back` at the end stayed, the `removed` characters between them were replaced by `inserted`. Counted in characters, not bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub front: usize,
    pub back: usize,
    pub removed: usize,
    pub inserted: String,
    /// The text of the `front` and `back` characters (what stayed of the leading name on each side).
    pub head: String,
    pub tail: String,
}

/// The edit that turns `before` into `after` (each keystroke is one: a typed or deleted character, a paste, a selection replaced).
pub fn edit_between(before: &str, after: &str) -> Edit {
    let a: Vec<char> = before.chars().collect();
    let b: Vec<char> = after.chars().collect();
    let front = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let back = a[front..].iter().rev().zip(b[front..].iter().rev()).take_while(|(x, y)| x == y).count();
    Edit {
        front,
        back,
        removed: a.len() - front - back,
        inserted: b[front..b.len() - back].iter().collect(),
        head: a[..front].iter().collect(),
        tail: a[a.len() - back..].iter().collect(),
    }
}

/// `edit` (made in another name) done to `name`. It is placed from the START of the name or from its END: from the side whose kept
/// text this name shares (a name that ends in the leading name's ".txt" but starts otherwise is edited from the end), and where both
/// or neither match, from the side the edit was nearer to in the leading name (typing at the beginning, Home then Delete: the start;
/// typing at the end, End then Backspace: the end). So names of different lengths change alike: "File1", "File22" with Home, Delete
/// give "ile1", "ile22". When the whole leading name was replaced (`front` and `back` both 0) every name becomes the new text.
pub fn apply_edit(name: &str, edit: &Edit) -> String {
    let c: Vec<char> = name.chars().collect();
    if edit.front == 0 && edit.back == 0 {
        return edit.inserted.clone();
    }
    let len = c.len();
    let (head_ok, tail_ok) = (name.starts_with(&edit.head), name.ends_with(&edit.tail));
    let from_start = match (head_ok, tail_ok) {
        (true, false) => true,
        (false, true) => false,
        _ => edit.front <= edit.back,
    };
    let (start, end) = if from_start {
        let start = edit.front.min(len);
        (start, (start + edit.removed).min(len))
    } else {
        let end = len.saturating_sub(edit.back);
        (end.saturating_sub(edit.removed), end)
    };
    let mut out: String = c[..start].iter().collect();
    out.push_str(&edit.inserted);
    out.extend(&c[end..]);
    out
}

/// The length of the extension `text` shows (its dot counted), for a name that had `original` (with its dot; empty for a folder, a name
/// without one, or where the list hides it). While `original` is still at the end it is that, so a name whose stem was deleted
/// (".png") keeps it; once the extension itself was edited it is what follows the last dot. Pure.
fn shown_ext_len(text: &str, original: &str) -> usize {
    if original.is_empty() {
        0
    } else if text.ends_with(original) {
        original.len()
    } else {
        text.rfind('.').filter(|dot| *dot > 0).map_or(0, |dot| text.len() - dot)
    }
}

/// The edit that turned the leading name `before` into `after`, done to `name`. An edit in front of the leading name's extension is made
/// in front of this name's own one and never reaches into it: counted over the whole name, deleting a long .mp4's name took the
/// extension off a shorter .png beside it (Discord, 2026-12-25). An edit of the extension itself is made as [`apply_edit`] places it.
/// `name_ext`, `lead_ext`: the extensions the two names had at the start ([`shown_ext_len`]). `replaced`: the text the edit took out, where
/// the box knows it: a whole name typed over is a new name for all of them. Told from the two texts alone, "Report" typed over with "R"
/// was a deletion at the end, and the other names kept their letters (Discord, 2026-12-25). Pure.
pub fn carry_edit(name: &str, name_ext: &str, before: &str, after: &str, lead_ext: &str, replaced: Option<&str>) -> String {
    let (stem, ext) = before.split_at(before.len() - shown_ext_len(before, lead_ext));
    let all = !before.is_empty() && replaced == Some(before);
    let Some(after_stem) = after.strip_suffix(ext) else {
        if all {
            return after.to_string();
        }
        return apply_edit(name, &edit_between(before, after));
    };
    let (own, keep) = name.split_at(name.len() - shown_ext_len(name, name_ext));
    if all || (!stem.is_empty() && replaced == Some(stem)) {
        return format!("{after_stem}{keep}");
    }
    apply_edit(own, &edit_between(stem, after_stem)) + keep
}

/// The tokens the in-place rename can insert ({n:02}, {today}, {created}, {date}), filled in for one item: `n` is its place in the
/// view (from 1), the dates are the item's own. Other braces stay as they are.
pub fn fill_tokens(text: &str, n: i64, modified_ms: i64, created_ms: i64) -> String {
    let dates = Dates { modified: format_date(modified_ms), created: format_date(created_ms), today: chrono::Local::now().format("%Y-%m-%d").to_string() };
    expand_template(text, |tok| match tok {
        "date" => Some(dates.modified.clone()),
        "created" => Some(dates.created.clone()),
        "today" => Some(dates.today.clone()),
        "n" => Some(n.to_string()),
        t if t.starts_with("n:") => t[2..].parse::<usize>().ok().map(|w| format!("{n:0w$}", w = w.min(32))),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    /// A folder's name has no extension: its number goes after the whole name (#6858).
    /// Issue 7318: names typed one by one keep the extension unless it is renamed too, and go through the same checks as the others.
    #[test]
    fn names_typed_one_by_one() {
        use super::{Mode, RenameError, RenameItem, RenameSpec, compute};
        let items = [RenameItem::new("a.jpg", false, 0), RenameItem::new("b.jpg", false, 0), RenameItem::new("v1.2", true, 0)];
        let run = |names: [Option<&str>; 3], include_ext: bool| {
            let mut spec = RenameSpec::new(Mode::Names(names.iter().map(|n| n.map(str::to_string)).collect()));
            spec.include_ext = include_ext;
            spec.existing = RenameSpec::existing_set(["Taken.jpg"]);
            compute(&items, &spec)
        };
        assert_eq!(run([Some("beach"), None, Some("v1.3")], false), [Ok("beach.jpg".into()), Ok("b.jpg".into()), Ok("v1.3".into())]);
        assert_eq!(run([Some("beach.png"), None, None], true)[0], Ok("beach.png".into()));
        assert_eq!(run([Some("b"), Some("a"), None], false), [Ok("b.jpg".into()), Ok("a.jpg".into()), Ok("v1.2".into())], "two names can be swapped");
        assert_eq!(run([Some("b"), None, None], false)[0], Err(RenameError::Duplicate));
        assert_eq!(run([Some("taken"), Some("x/y"), None], false)[..2], [Err(RenameError::Exists), Err(RenameError::InvalidChars)]);
        assert_eq!(run([Some(""), None, None], true)[0], Err(RenameError::Empty));
    }

    #[test]
    fn f2_numbers_the_whole_folder_name_even_when_it_contains_a_dot() {
        let explorer = |n: u32| format!(" ({n})");
        let folders = vec!["Release 1.2".to_string(); 2];
        let names = super::number_same_names(&folders, |_| true, explorer, |n| n == "Release 1.2 (1)").unwrap();
        assert_eq!(names, ["Release 1.2 (2)", "Release 1.2 (3)"]);

        // A folder and a file can end up with the same name. Skipping a number must not switch their kinds.
        let mixed = vec!["report.txt".to_string(); 2];
        let names = super::number_same_names(&mixed, |i| i == 0, |n| format!("_{n:02}"), |n| n == "report.txt_01").unwrap();
        assert_eq!(names, ["report.txt_02", "report_03.txt"]);
    }

    /// Discussion 1214: several items renamed to one name are numbered as File Explorer numbers them.
    #[test]
    fn several_items_renamed_to_one_name_are_numbered() {
        let explorer = |n: u32| format!(" ({n})");
        let same = vec!["Holiday".to_string(); 3];
        assert_eq!(super::number_same_names(&same, |_| false, explorer, |_| false).unwrap(), ["Holiday (1)", "Holiday (2)", "Holiday (3)"]);
        let with_ext = vec!["photo.jpg".to_string(), "PHOTO.jpg".to_string()];
        assert_eq!(super::number_same_names(&with_ext, |_| false, explorer, |_| false).unwrap(), ["photo (1).jpg", "photo (2).jpg"]);
        // a number another item of the folder already has is skipped
        assert_eq!(super::number_same_names(&same[..2], |_| false, explorer, |n| n == "Holiday (1)").unwrap(), ["Holiday (2)", "Holiday (3)"]);
        assert!(super::number_same_names(&["a".to_string(), "b".to_string()], |_| false, explorer, |_| false).is_none(), "different names stay");
        assert!(super::number_same_names(&["a".to_string()], |_| false, explorer, |_| false).is_none(), "one item stays");
        assert_eq!(super::number_same_names(&vec![".env".to_string(); 2], |_| false, explorer, |_| false).unwrap(), [".env (1)", ".env (2)"]);
        // the number written another way stays before the extension, and a taken name is still skipped (issue 5754)
        let low_line = |n: u32| format!("_{n:02}");
        assert_eq!(super::number_same_names(&with_ext, |_| false, low_line, |n| n == "photo_01.jpg").unwrap(), ["photo_02.jpg", "photo_03.jpg"]);
        // a name at the limit is shortened so the number fits, for a file and for a folder
        for (long, folder) in [(format!("{}.txt", "a".repeat(251)), false), ("a".repeat(255), true), (format!("{}.txt", "\u{1f600}".repeat(125)), false)] {
            let numbered = super::number_same_names(&vec![long; 2], |_| folder, explorer, |_| false).unwrap();
            assert!(numbered.iter().all(|n| super::validate(n).is_ok()), "{numbered:?}");
            assert!(numbered[0].contains(" (1)") && numbered[1].contains(" (2)"), "{numbered:?}");
        }
        // an extension that leaves no room for the number has no numbered name
        let long_ext = format!("a.{}", "b".repeat(252));
        assert_eq!(super::number_same_names(&vec![long_ext; 2], |_| false, explorer, |_| false), None);
    }

    /// Issue 370's own examples, and the rest of the characters.
    #[test]
    fn a_name_with_characters_windows_refuses_is_tidied_as_written() {
        use super::tidy_name;
        assert_eq!(tidy_name("Report: draft 2026?.txt"), "Report - draft 2026.txt");
        assert_eq!(tidy_name("Notes: Q4 \"final\""), "Notes - Q4 'final'");
        assert_eq!(tidy_name("Notes:  Final.txt"), "Notes -  Final.txt");
        assert_eq!(tidy_name("this *  that"), "this  that");
        assert_eq!(tidy_name("Episode 1: The Beginning"), "Episode 1 - The Beginning");
        assert_eq!(tidy_name("Episode 1 : The Beginning"), "Episode 1 - The Beginning", "no double spaces around the dash");
        assert_eq!(tidy_name("AC/DC 1\\2 | live"), "AC-DC 1-2 - live");
        assert_eq!(tidy_name("what? <why>*"), "what why");
        assert_eq!(tidy_name("trailing dots..  "), "trailing dots");
        assert_eq!(tidy_name("a\tb"), "ab", "control characters go");
        assert_eq!(tidy_name("fine name.txt"), "fine name.txt", "a good name is left as it is");
        assert_eq!(tidy_name("doc2   .docx"), "doc2.docx", "spaces before the extension go, as in File Explorer");
        assert_eq!(tidy_name("a .b.txt"), "a .b.txt", "only before the last dot");
        assert_eq!(tidy_name("photo 1 . jpg"), "photo 1. jpg");
        assert_eq!(tidy_name("Beethoven  Symphony No. 5"), "Beethoven  Symphony No. 5", "typed spaces stay (issue 6318)");
        assert_eq!(tidy_name("Beethoven  Symphony: No. 5"), "Beethoven  Symphony - No. 5", "also where something else is tidied");
        assert_eq!(tidy_name("this * that"), "this that", "no double space where a character went");
        assert_eq!(tidy_name("???"), "", "nothing left: the caller says so");
    }

    use super::*;

    #[test]
    fn names_that_differ_only_in_case_and_stay_do_not_stop_the_rest() {
        let items: Vec<RenameItem> = ["Makefile", "makefile", "readme", "IMG_1.png"].iter().map(|s| RenameItem::new(*s, false, 0)).collect();
        let find = |find: &str, replace: &str| {
            let mode = Mode::FindReplace { find: find.into(), replace: replace.into(), case_insensitive: false, regex: false };
            compute(&items, &RenameSpec { existing: RenameSpec::existing_set(["README"]), ..RenameSpec::new(mode) })
        };
        assert_eq!(find("IMG_", "Photo "), [Ok("Makefile".into()), Ok("makefile".into()), Ok("readme".into()), Ok("Photo 1.png".into())]);
        // a name that changes into one of them is still refused, and so is the one it would meet
        assert_eq!(find("IMG_1.png", "x")[3], Ok("IMG_1.png".into()));
        let r = find("Make", "make");
        assert_eq!(r[..3], [Err(RenameError::Duplicate), Err(RenameError::Duplicate), Ok("readme".into())]);
        assert_eq!(find("readme", "Readme")[2], Err(RenameError::Exists));
    }

    #[test]
    fn a_name_that_stays_is_no_mistake_of_the_rename() {
        let items: Vec<RenameItem> = ["shot 12:30.png", "IMG_1.png", "NUL"].iter().map(|s| RenameItem::new(*s, false, 0)).collect();
        let find = |find: &str| RenameSpec::new(Mode::FindReplace { find: find.into(), replace: "Photo ".into(), case_insensitive: false, regex: false });
        let names = |spec: &RenameSpec| compute(&items, spec);
        assert_eq!(names(&find("IMG_")), [Ok("shot 12:30.png".into()), Ok("Photo 1.png".into()), Ok("NUL".into())]);
        // one that does change has to be right
        assert_eq!(names(&find("shot "))[0], Err(RenameError::InvalidChars));
    }

    #[test]
    fn an_edit_in_one_name_happens_in_all_of_them() {
        let all = |names: &[&str], before: &str, after: &str| -> Vec<String> {
            let e = edit_between(before, after);
            names.iter().map(|n| apply_edit(n, &e)).collect()
        };
        // the issue's own example: Home, Delete
        assert_eq!(all(&["File1", "File2", "File33"], "File1", "ile1"), ["ile1", "ile2", "ile33"]);
        // typed at the start and at the end
        assert_eq!(all(&["a", "bbb"], "a", "Xa"), ["Xa", "Xbbb"]);
        assert_eq!(all(&["a", "bbb"], "a", "a_x"), ["a_x", "bbb_x"]);
        // End, Backspace
        assert_eq!(all(&["File1", "File22"], "File1", "File"), ["File", "File2"]);
        // before the extension, when it is shown
        assert_eq!(all(&["a.txt", "long name.txt"], "a.txt", "a 2.txt"), ["a 2.txt", "long name 2.txt"]);
        // the whole name replaced
        assert_eq!(all(&["one", "three"], "one", "P"), ["P", "P"]);
        // a name too short to reach the edited part stays as it is
        assert_eq!(all(&["abcdef", "ab"], "abcdef", "abf"), ["abf", "ab"]);
        // characters, not bytes
        assert_eq!(all(&["Özet", "Çiçek"], "Özet", "zet"), ["zet", "içek"]);
    }

    /// Discord, 2026-12-25: a video and a screenshot renamed together, and the screenshot lost its ".png".
    #[test]
    fn an_edit_of_the_name_leaves_every_extension() {
        // each keystroke is an edit of its own, as the box reports them
        fn typed(lead: &str, lead_ext: &str, others: &[(&str, &str)], steps: &[&str]) -> Vec<String> {
            let mut before = lead.to_string();
            let mut names: Vec<String> = others.iter().map(|(n, _)| n.to_string()).collect();
            for now in steps {
                for (n, (_, ext)) in names.iter_mut().zip(others) {
                    *n = carry_edit(n, ext, &before, now, lead_ext, None);
                }
                before = now.to_string();
            }
            names
        }
        let others = [("Shot.png", ".png"), ("A much longer name.jpeg", ".jpeg")];
        // the name deleted at once, then a new one typed, a dot in it
        assert_eq!(typed("Recording.mp4", ".mp4", &others, &[".mp4"]), [".png", ".jpeg"]);
        assert_eq!(typed("Recording.mp4", ".mp4", &others, &[".mp4", "4.mp4", "4..mp4", "4. .mp4", "4. M.mp4"]), ["4. M.png", "4. M.jpeg"]);
        // deleted one Backspace after another
        let back: Vec<String> = (0..9).rev().map(|n| format!("{}.mp4", &"Recording"[..n])).collect();
        assert_eq!(typed("Recording.mp4", ".mp4", &others, &back.iter().map(String::as_str).collect::<Vec<_>>()), [".png", ".jpeg"]);
        // typed at the end, a dot too: in front of every extension
        assert_eq!(typed("a.mp4", ".mp4", &others, &["a..mp4", "a.2.mp4"]), ["Shot.2.png", "A much longer name.2.jpeg"]);
        // the leading item is a folder (or its extension is hidden): the files keep theirs
        assert_eq!(typed("Trip", "", &others, &["P", "Pa"]), ["Pa.png", "Pa.jpeg"]);
        // a dot in a folder's name, and in a name whose extension the list hides, is no extension
        assert_eq!(typed("a.mp4", ".mp4", &[("v1.2", "")], &["a_x.mp4"]), ["v1.2_x"]);
        // the extension itself edited in the leading name: placed as before
        assert_eq!(typed("a.txt", ".txt", &[("bb.txt", ".txt")], &["a.tx", "a.t", "a.", "a.m", "a.md"]), ["bb.md"]);
    }

    /// Discord, 2026-12-25: Ctrl+A and a new name that shares its first or last letter with the old one.
    #[test]
    fn a_whole_name_typed_over_is_the_new_name_of_all() {
        let carry = |name: &str, ext: &str, before: &str, after: &str, lead: &str, replaced: &str| carry_edit(name, ext, before, after, lead, Some(replaced));
        // the name part selected, its first letter typed again
        assert_eq!(carry("Shot.png", ".png", "Report.mp4", "R.mp4", ".mp4", "Report"), "R.png");
        // and its last one
        assert_eq!(carry("Shot.png", ".png", "Report.mp4", "t.mp4", ".mp4", "Report"), "t.png");
        // folders, or hidden extensions: the box holds the name alone
        assert_eq!(carry("Holiday", "", "Trip", "T", "", "Trip"), "T");
        // the extension selected as well: gone from the leading name, and from the others
        assert_eq!(carry("Shot.png", ".png", "Report.mp4", "R", ".mp4", "Report.mp4"), "R");
        // pasted over with a name that has the same extension: the others keep their own
        assert_eq!(carry("Shot.png", ".png", "Report.mp4", "Rome.mp4", ".mp4", "Report.mp4"), "Rome.png");
        // a part typed over, or one letter deleted, is an edit in place as before
        assert_eq!(carry("Shot 1.png", ".png", "Report 1.mp4", "Report 2.mp4", ".mp4", "1"), "Shot 2.png");
        assert_eq!(carry("Shot.png", ".png", "Report.mp4", "Repor.mp4", ".mp4", "t"), "Sho.png");
    }

    #[test]
    fn the_inserted_tokens_are_filled_for_each_item() {
        assert_eq!(fill_tokens("Trip_{n:02}", 7, 0, 0), "Trip_07");
        assert_eq!(fill_tokens("{n}-{weird}", 3, 0, 0), "3-{weird}");
        let day = 1_700_000_000_000; // 2023-11-14/15 depending on the zone
        assert!(fill_tokens("{date}", 1, day, 0).starts_with("2023-11-1"));
        assert_eq!(fill_tokens("{today}", 1, 0, 0), chrono::Local::now().format("%Y-%m-%d").to_string());
        // 0 is an unknown time, not 1 January 1970
        assert_eq!(fill_tokens("{created}_{date}_{n}", 1, 0, 0), "__1");
    }

    fn items(n: &[&str]) -> Vec<RenameItem> {
        n.iter().map(|s| RenameItem::new(*s, false, 0)).collect()
    }
    fn ok(v: Vec<Result<String, RenameError>>) -> Vec<String> {
        v.into_iter().map(|r| r.unwrap()).collect()
    }
    fn pat(p: &str, start: i64, step: i64) -> RenameSpec {
        RenameSpec::new(Mode::Pattern { pattern: p.into(), start, step })
    }
    fn fr(f: &str, r: &str, ci: bool, regex: bool) -> RenameSpec {
        RenameSpec::new(Mode::FindReplace { find: f.into(), replace: r.into(), case_insensitive: ci, regex })
    }
    fn st(a: &str, b: &str) -> Step {
        Step { from: a.into(), to: b.into() }
    }

    #[test]
    fn counter_padding_and_step() {
        let r = ok(compute(&items(&["a.jpg", "b.jpg", "c.png"]), &pat("Tatil_{n:03}", 1, 1)));
        assert_eq!(r, ["Tatil_001.jpg", "Tatil_002.jpg", "Tatil_003.png"]);
        let r = ok(compute(&items(&["a.txt", "b.txt"]), &pat("{n:02}-{name}", 10, 5)));
        assert_eq!(r, ["10-a.txt", "15-b.txt"]);
        let r = ok(compute(&items(&["x.txt", "y.txt"]), &pat("f{n}", 99, 1)));
        assert_eq!(r, ["f99.txt", "f100.txt"]);
    }

    #[test]
    fn pattern_ext_and_unknown_tokens() {
        assert_eq!(ok(compute(&items(&["a.b"]), &pat("{ext}{foo}", 1, 1))), ["b{foo}.b"]);
        let mut s = pat("{name}.{ext}", 1, 1);
        s.include_ext = true;
        assert_eq!(ok(compute(&items(&["a.b"]), &s)), ["a.b.b"]);
    }

    #[test]
    fn created_and_today_tokens() {
        let it = vec![RenameItem::new("a.txt", false, 1_700_000_000_000).with_created(1_600_000_000_000)];
        let r = ok(compute(&it, &pat("{created}_{today}", 1, 1)));
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(r[0].starts_with("2020-09-1"), "{r:?}");
        assert!(r[0].contains(&format!("_{today}")), "{r:?}");
        // an unknown creation time leaves the token empty, not 1970-01-01
        let it = vec![RenameItem::new("a.txt", false, 1_700_000_000_000)];
        assert_eq!(ok(compute(&it, &pat("{created}{name}", 1, 1))), ["a.txt"]);
    }

    #[test]
    fn date_token() {
        let it = vec![RenameItem::new("a.txt", false, 1_700_000_000_000)];
        let r = ok(compute(&it, &pat("{date}", 1, 1)));
        assert!(r[0].ends_with(".txt") && r[0].len() == "2023-11-14.txt".len(), "{r:?}");
    }

    #[test]
    fn find_replace_plain_and_case() {
        assert_eq!(ok(compute(&items(&["IMG_1.jpg", "img_2.jpg"]), &fr("img", "Foto", true, false))), ["Foto_1.jpg", "Foto_2.jpg"]);
        assert_eq!(ok(compute(&items(&["IMG_1.jpg", "img_2.jpg"]), &fr("img", "Foto", false, false))), ["IMG_1.jpg", "Foto_2.jpg"]);
        // '$' is literal in plain mode
        assert_eq!(ok(compute(&items(&["a.txt"]), &fr("a", "$1", false, false))), ["$1.txt"]);
        // extension untouched by default
        assert_eq!(ok(compute(&items(&["txt.txt"]), &fr("txt", "doc", false, false))), ["doc.txt"]);
        let mut s = fr("txt", "md", false, false);
        s.include_ext = true;
        assert_eq!(ok(compute(&items(&["txt.txt"]), &s)), ["md.md"]);
    }

    #[test]
    fn regex_groups() {
        let s = fr(r"(\d{4})-(\d{2})-(\d{2})", "$3.$2.$1", false, true);
        assert_eq!(ok(compute(&items(&["rapor 2024-03-15.pdf"]), &s)), ["rapor 15.03.2024.pdf"]);
        assert!(matches!(compute(&items(&["a"]), &fr("(", "", false, true))[0], Err(RenameError::BadRegex(_))));
    }

    /// `$1` is group 1 whatever is typed after it: "IMG_001.jpg" with `IMG_(\d+)` and `Trip $1_edit` became "Trip .jpg".
    #[test]
    fn a_group_number_ends_where_its_digits_end() {
        let one = |find: &str, replace: &str, name: &str| ok(compute(&items(&[name]), &fr(find, replace, false, true))).remove(0);
        assert_eq!(one(r"IMG_(\d+)", "Trip $1_edit", "IMG_001.jpg"), "Trip 001_edit.jpg");
        assert_eq!(one(r"(\w+)-(\w+)", "$2x$1y", "a-b.txt"), "bxay.txt");
        // the longest number that is a group: with one group, `$10` is group 1 and a "0"
        assert_eq!(one(r"v(\d)", "v$10", "v2.txt"), "v20.txt");
        assert_eq!(one("(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)", "$10$1", "abcdefghij.txt"), "ja.txt");
        // a number no group has stays as typed instead of vanishing
        assert_eq!(one("(a)", "$1 $5", "a.txt"), "a $5.txt");
        // what the crate reads itself is left to it: the whole match, braces, names and an escaped dollar
        assert_eq!(one("(?<year>\\d+)", "$0 ${1}_ $year ${year}_ $$1", "24.txt"), "24 24_ 24 24_ $1.txt");
        // a brace that is never closed is text, and the group after it is still read
        assert_eq!(one("(a)", "${ $1_b", "a.txt"), "${ a_b.txt");
        assert_eq!(one("(a)", "[${x $1}]$1", "a.txt"), "[]a.txt");
        assert_eq!(one("(a)", "$99999999999999999999999 $", "a.txt"), "$99999999999999999999999 $.txt");
    }

    #[test]
    fn case_modes() {
        let c = |k| RenameSpec::new(Mode::Case(k));
        assert_eq!(ok(compute(&items(&["Hello World.TXT"]), &c(CaseKind::Upper))), ["HELLO WORLD.TXT"]);
        assert_eq!(ok(compute(&items(&["Hello World.TXT"]), &c(CaseKind::Lower))), ["hello world.TXT"]);
        assert_eq!(ok(compute(&items(&["hELLO wORLD-foo_bar.txt"]), &c(CaseKind::Title))), ["Hello World-Foo_Bar.txt"]);
        let mut s = c(CaseKind::Lower);
        s.include_ext = true;
        assert_eq!(ok(compute(&items(&["A.TXT"]), &s)), ["a.txt"]);
    }

    #[test]
    fn prefix_suffix() {
        let s = RenameSpec::new(Mode::PrefixSuffix { prefix: "yeni_".into(), suffix: "_v2".into() });
        assert_eq!(ok(compute(&items(&["a.txt", ".env"]), &s)), ["yeni_a_v2.txt", "yeni_.env_v2"]);
    }

    #[test]
    fn conflicts() {
        let r = compute(&items(&["a.txt", "b.txt"]), &pat("same", 1, 1));
        assert_eq!(r, vec![Err(RenameError::Duplicate), Err(RenameError::Duplicate)]);
        // case-insensitive duplicate: "a" -> "B" collides with existing batch target "b"
        let r = compute(&items(&["a", "b"]), &fr("a", "B", false, false));
        assert_eq!(r[0], Err(RenameError::Duplicate));
        assert_eq!(compute(&items(&["a.txt"]), &pat("x:y", 1, 1))[0], Err(RenameError::InvalidChars));
        assert_eq!(compute(&items(&["a"]), &pat("con", 1, 1))[0], Err(RenameError::Reserved));
        assert_eq!(validate("NUL.txt"), Err(RenameError::Reserved));
        assert_eq!(validate("console"), Ok(()));
        assert_eq!(compute(&items(&["a"]), &pat("", 1, 1))[0], Err(RenameError::Empty));
        assert_eq!(validate("a."), Err(RenameError::TrailingDotSpace));
        let mut s = pat("keep", 1, 1);
        s.existing = RenameSpec::existing_set(["KEEP"]);
        assert_eq!(compute(&items(&["a"]), &s)[0], Err(RenameError::Exists));
    }

    /// CONIN$/CONOUT$ and COM/LPT with a superscript ¹, ² or ³ are reserved device names too,
    /// the way archive extraction already treats them; near names stay allowed.
    #[test]
    fn reserved_device_names_beyond_the_usual_list_are_refused() {
        for name in ["CONIN$", "conout$.txt", "COM0", "lpt0.txt", "COM¹", "lpt².log", "COM³.txt", "LPT¹", "conın$.txt"] {
            assert_eq!(validate(name), Err(RenameError::Reserved), "{name}");
        }
        for name in ["COM10", "CONSOLE", "COM¹0"] {
            assert_eq!(validate(name), Ok(()), "{name}");
        }
    }

    /// Windows limits a name to 255 UTF-16 units, not 255 characters: 128 emoji are 256 units and
    /// cannot be made, though they are only 128 characters. The organizer already counts units.
    #[test]
    fn a_name_too_long_in_utf16_units_is_refused() {
        assert_eq!(validate(&"a".repeat(255)), Ok(()));
        assert_eq!(validate(&"a".repeat(256)), Err(RenameError::TooLong));
        assert_eq!(validate(&"😀".repeat(127)), Ok(()));
        assert_eq!(validate(&"😀".repeat(128)), Err(RenameError::TooLong));
    }

    #[test]
    fn swap_names_are_valid() {
        // Reversing a<->b: targets equal each other's old names but are distinct, so no conflict.
        let r = compute(&items(&["a", "b"]), &pat("{n}", 2, -1));
        assert_eq!(ok(r), ["2", "1"]);
        let pairs = vec![("a".to_string(), "b".to_string()), ("b".to_string(), "a".to_string())];
        let steps = plan(&pairs, |i| format!("~tmp{i}"));
        assert_eq!(steps, vec![st("a", "~tmp0"), st("b", "~tmp1"), st("~tmp0", "b"), st("~tmp1", "a")]);
    }

    #[test]
    fn plan_chain_and_simple() {
        let pairs = vec![
            ("a".to_string(), "b".to_string()),
            ("b".to_string(), "c".to_string()),
            ("x".into(), "y".into()),
            ("same".into(), "same".into()),
        ];
        let steps = plan(&pairs, |i| format!("~t{i}"));
        let mut fs: HashSet<String> = ["a", "b", "x", "same"].iter().map(|s| s.to_string()).collect();
        for Step { from, to } in steps {
            assert!(fs.remove(&from), "missing {from}");
            assert!(fs.insert(to.clone()), "overwrite {to}");
        }
        let want: HashSet<String> = ["b", "c", "y", "same"].iter().map(|s| s.to_string()).collect();
        assert_eq!(fs, want);
        assert_eq!(plan(&[("a.txt".into(), "A.txt".into())], |i| format!("~t{i}")), vec![st("a.txt", "A.txt")]);
    }

    #[test]
    fn a_taken_name_gets_the_first_free_number() {
        let taken = |names: &'static [&'static str]| move |n: &str| names.contains(&n);
        assert_eq!(free_name("a.txt", false, taken(&["a.txt"])).as_deref(), Some("a (2).txt"));
        assert_eq!(free_name("a.txt", false, taken(&["a.txt", "a (2).txt", "a (3).txt"])).as_deref(), Some("a (4).txt"));
        assert_eq!(free_name("v1.2", true, taken(&["v1.2"])).as_deref(), Some("v1.2 (2)"), "a folder's dot is not an extension");
        assert_eq!(free_name(".gitignore", false, taken(&[])).as_deref(), Some(".gitignore (2)"));
        assert_eq!(free_name("a.txt", false, |_| true), None);
        for long in [format!("{}.txt", "a".repeat(251)), format!("{}.txt", "😀".repeat(125))] {
            let free = free_name(&long, false, |_| false).unwrap();
            assert!(free.ends_with(" (2).txt") && validate(&free).is_ok(), "{free}");
        }
        // an extension that leaves no room for the number has no free name
        assert_eq!(free_name(&format!("a.{}", "b".repeat(252)), false, |_| false), None);
    }

    #[test]
    fn shortcut_extensions_match_case_insensitively() {
        for ext in ["lnk", ".lnk", "LNK", ".URL", "pif", ".PIF", "appref-ms", ".AppRef-MS"] {
            assert!(is_shortcut_ext(ext), "{ext}");
        }
        for ext in ["", ".", "txt", ".exe", "lnkx", "my-lnk"] {
            assert!(!is_shortcut_ext(ext), "{ext}");
        }
        assert!(has_shortcut_ext("4-Media.lnk"));
        assert!(has_shortcut_ext("Site.URL"));
        assert!(has_shortcut_ext("My.App.appref-ms"));
        assert!(!has_shortcut_ext(".lnk"));
        assert!(!has_shortcut_ext("report.pdf"));
    }
}
