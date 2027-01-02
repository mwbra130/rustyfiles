//! Rules + file facts -> a plan. Pure: nothing here reads or writes a file. Whether a name
//! exists is asked through `PlanContext::exists`, so the tests can answer from a set.
//!
//! What a plan guarantees:
//! * the first enabled rule that matches a file decides what happens to it;
//! * nothing is ever overwritten: a name that is taken (on disk, or by an earlier step of the
//!   same plan) gets " (2)", " (3)" ... before the extension;
//! * a file that already is where the rule wants it makes no step;
//! * a rule whose result would be matched by a rule of the same folder again (a loop) makes no
//!   steps at all and is reported in [`Plan::loops`].

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use chrono::{Datelike, FixedOffset, Local};

use super::rule::{Action, FileFact, FileKind, PreparedFact, PreparedRule, Rule, RuleProblem, clean_value, ext_of, stem_of, trim_name};
use super::safety::{ProtectedPaths, Refusal, is_inside, is_partial_download, norm, parent_slice};
use crate::rename;

/// The longest path the organizer makes, in UTF-16 units: Windows' extended-length maximum
/// (32 767, the terminating NUL included) less that NUL and the eight units of the longest
/// extended-length prefix the move engine adds. Its own engine takes such paths
/// (rf_win::organize::long_path), so Explorer's 260-character limit is not the organizer's
/// (issue 2649).
pub const MAX_PATH_UNITS: usize = 32_767 - 8 - 1;
/// The longest file name NTFS takes (UTF-16 units).
pub const MAX_NAME_UNITS: usize = 255;
/// How far the numbering of a name goes before the file is given up.
const MAX_CLASH: u32 = 9999;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dest {
    /// To this full path (a different folder, a different name, or both).
    Move(PathBuf),
    Recycle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub source: PathBuf,
    pub dest: Dest,
    pub rule_id: u32,
    pub rule_name: String,
    /// The folder the rule watches: the source must be inside it when the step runs.
    pub root: PathBuf,
    pub subfolders: bool,
    /// What the file looked like when it was planned. The runner leaves a file alone when it is
    /// not the same any more (a preview can stay open for minutes; something else may have been
    /// written to that name since).
    pub size: u64,
    pub modified_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The name the template makes is not a valid Windows name (reserved name, empty...).
    InvalidName,
    PathTooLong,
    /// The destination uses the file's date and the file has none.
    NoDate,
    /// Thousands of files already have the name.
    TooManyClashes,
    /// The rule sends files into a place that is kept free of them (Windows, Program Files,
    /// AppData, the app's own folders).
    ProtectedDest,
}

impl SkipReason {
    pub fn text(self) -> &'static str {
        match self {
            SkipReason::InvalidName => T!("Şablonun ürettiği ad geçerli bir Windows adı değil"),
            SkipReason::PathTooLong => T!("Yeni yol çok uzun"),
            SkipReason::NoDate => T!("Dosyanın tarihi bilinmiyor"),
            SkipReason::TooManyClashes => T!("Aynı adlı çok fazla dosya var"),
            SkipReason::ProtectedDest => T!("Hedef klasör korunuyor (Windows, Program Files, AppData ya da uygulamanın klasörü)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub source: PathBuf,
    pub rule_id: u32,
    pub rule_name: String,
    pub reason: SkipReason,
}

/// A rule that was left out of the run, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    Problem(RuleProblem),
    Refused(Refusal),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub skipped: Vec<Skipped>,
    /// Rules (id, name) whose result a rule of the same folder would match again: no steps.
    pub loops: Vec<(u32, String)>,
    /// Enabled rules that cannot be used (id, name, why).
    pub unusable: Vec<(u32, String, Unusable)>,
    /// Matched files that already are where the rule wants them.
    pub in_place: usize,
    /// Files left alone without a word: hidden or system, partial downloads, the app's own
    /// files, shortcuts to a destination.
    pub ignored: usize,
}

pub struct PlanContext<'a> {
    pub now_ms: i64,
    /// The offset from UTC the dates of `{year}` `{month}` `{day}` are taken in; `None` = the
    /// computer's time zone at that moment.
    pub offset_secs: Option<i32>,
    /// Kind from a lower-case extension (to judge the result of a rename).
    pub classify: fn(&str) -> FileKind,
    /// What `{kind}` expands to, by [`FileKind::index`].
    pub kind_labels: [String; 7],
    /// Does a file or folder with this path exist?
    pub exists: &'a dyn Fn(&Path) -> bool,
    pub protected: &'a ProtectedPaths,
}

impl<'a> PlanContext<'a> {
    pub fn new(now_ms: i64, classify: fn(&str) -> FileKind, exists: &'a dyn Fn(&Path) -> bool, protected: &'a ProtectedPaths) -> Self {
        Self { now_ms, offset_secs: None, classify, kind_labels: FileKind::ALL.map(|k| k.english_label().to_string()), exists, protected }
    }
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn truncate_units(s: &str, budget: usize) -> &str {
    let mut used = 0;
    for (i, c) in s.char_indices() {
        used += c.len_utf16();
        if used > budget {
            return &s[..i];
        }
    }
    s
}

/// `name` with " (n)" before the extension, shortened to fit a file name if it has to:
/// `foto.jpg`, 2 -> `foto (2).jpg`.
pub fn numbered_name(name: &str, n: u32) -> String {
    let (stem, ext) = (stem_of(name), ext_of(name));
    let suffix = format!(" ({n})");
    let ext_part = if ext.is_empty() { String::new() } else { format!(".{ext}") };
    let budget = MAX_NAME_UNITS.saturating_sub(units(&suffix) + units(&ext_part));
    let stem = trim_name(truncate_units(stem, budget));
    format!("{stem}{suffix}{ext_part}")
}

/// The date parts of `ms` in the wanted time zone.
fn ymd(ms: i64, offset: Option<i32>) -> Option<(i32, u32, u32)> {
    let utc = chrono::DateTime::from_timestamp_millis(ms)?;
    let d = match offset {
        Some(s) => utc.with_timezone(&FixedOffset::east_opt(s)?).date_naive(),
        None => utc.with_timezone(&Local).date_naive(),
    };
    Some((d.year(), d.month(), d.day()))
}

struct Vars<'a> {
    stem: &'a str,
    ext: &'a str,
    kind: &'a str,
    ymd: Option<(i32, u32, u32)>,
}

impl Vars<'_> {
    fn get(&self, tok: &str) -> Option<String> {
        match tok {
            "name" => Some(clean_value(self.stem)),
            "ext" => Some(clean_value(self.ext)),
            "kind" => Some(clean_value(self.kind)),
            "year" => self.ymd.map(|(y, _, _)| format!("{y:04}")),
            "month" => self.ymd.map(|(_, m, _)| format!("{m:02}")),
            "day" => self.ymd.map(|(_, _, d)| format!("{d:02}")),
            _ => None,
        }
    }
}

/// Whether the template asks for `{year}`, `{month}` or `{day}`, read the way
/// `expand_template` reads tokens (an unclosed brace is literal text) without building
/// the expanded string just to throw it away.
fn uses_date(template: &str) -> bool {
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else { return false };
        if matches!(&after[..close], "year" | "month" | "day") {
            return true;
        }
        rest = &after[close + 1..];
    }
    false
}

fn vars_for<'a>(f: &'a FileFact, ctx: &'a PlanContext, template: &str) -> Result<Vars<'a>, SkipReason> {
    // The date is worked out only when the template asks for it: a `{name}` rename of a
    // folder full of files paid a time-zone conversion per file for nothing.
    // Only 0 is unknown: a negative time is a real date before 1970 (issue 2615).
    let date = if uses_date(template) {
        let t = if f.modified_ms != 0 { f.modified_ms } else { f.created_ms };
        match if t != 0 { ymd(t, ctx.offset_secs) } else { None } {
            Some(d) => Some(d),
            None => return Err(SkipReason::NoDate),
        }
    } else {
        None
    };
    Ok(Vars { stem: stem_of(&f.name), ext: ext_of(&f.name), kind: &ctx.kind_labels[f.kind.index()], ymd: date })
}

fn absolute(folder: &Path, base: &Path) -> PathBuf {
    if folder.is_absolute() { folder.to_path_buf() } else { base.join(folder) }
}

/// The folder a template makes for a file: every part is expanded and checked on its own, so
/// nothing a file name holds can add a folder level.
fn expand_dir(template: &str, rule: &Rule, f: &FileFact, ctx: &PlanContext) -> Result<PathBuf, SkipReason> {
    let vars = vars_for(f, ctx, template)?;
    let mut out = PathBuf::new();
    for c in Path::new(template).components() {
        match c {
            Component::Normal(n) => {
                let seg = rename::expand_template(&n.to_string_lossy(), |t| vars.get(t));
                let seg = trim_name(&seg);
                if rename::validate(seg).is_err() {
                    return Err(SkipReason::InvalidName);
                }
                out.push(seg);
            }
            Component::ParentDir => return Err(SkipReason::InvalidName),
            other => out.push(other.as_os_str()),
        }
    }
    Ok(absolute(&out, &rule.folder))
}

fn expand_name(template: &str, f: &FileFact, ctx: &PlanContext) -> Result<String, SkipReason> {
    let vars = vars_for(f, ctx, template)?;
    let name = rename::expand_template(template, |t| vars.get(t));
    let name = trim_name(&name);
    if rename::validate(name).is_err() || units(name) > MAX_NAME_UNITS {
        return Err(SkipReason::InvalidName);
    }
    Ok(name.to_string())
}

/// Where the rule wants the file, before any name is made unique.
fn wanted(rule: &Rule, f: &FileFact, ctx: &PlanContext) -> Result<Dest, SkipReason> {
    match &rule.action {
        Action::Recycle => Ok(Dest::Recycle),
        Action::MoveTo { folder } => Ok(Dest::Move(absolute(folder, &rule.folder).join(&f.name))),
        Action::MoveToTemplate { template } => Ok(Dest::Move(expand_dir(template, rule, f, ctx)?.join(&f.name))),
        Action::Rename { template } => Ok(Dest::Move(f.path.with_file_name(expand_name(template, f, ctx)?))),
    }
}

/// Where `rule` would put this file (or what it would call it), without looking at the
/// conditions, at names that exist or at loops: the live example of the rule editor.
pub fn preview_dest(rule: &Rule, f: &FileFact, ctx: &PlanContext) -> Result<Dest, SkipReason> {
    let d = wanted(rule, f, ctx)?;
    if let Dest::Move(p) = &d
        && units(&p.to_string_lossy()) > MAX_PATH_UNITS
    {
        return Err(SkipReason::PathTooLong);
    }
    Ok(d)
}

/// The folder a rule moves files into, as far as it is fixed (the part of a template before the
/// first variable). Shortcuts to it are left alone.
fn dest_root(rule: &Rule) -> Option<PathBuf> {
    match &rule.action {
        Action::MoveTo { folder } => Some(absolute(folder, &rule.folder)),
        Action::MoveToTemplate { template } => {
            let mut out = PathBuf::new();
            for c in Path::new(template).components() {
                if matches!(c, Component::Normal(n) if n.to_string_lossy().contains('{')) {
                    break;
                }
                out.push(c.as_os_str());
            }
            (!out.as_os_str().is_empty()).then(|| absolute(&out, &rule.folder))
        }
        Action::Rename { .. } | Action::Recycle => None,
    }
}

struct Usable {
    idx: usize,
    root: String,
    /// The rule's conditions cleaned and folded once for the whole plan.
    prepared: PreparedRule,
    /// Where the rule sends files, as far as it is fixed, already through `norm`: shortcuts to
    /// it are left alone, and that is asked for every file the rule takes.
    dest_root_norm: Option<String>,
}

struct Cand {
    fact: usize,
    rule: usize,
    /// The rule's place in `usable`, for its root and the rules that share it.
    usable: usize,
    /// The file's path and its destination, each through `norm` once: the loop check and the
    /// naming below both compare them, and the destination's text is what `taken` keeps.
    src_norm: String,
    dest: Result<Dest, SkipReason>,
    dest_norm: Option<String>,
}

/// Does `rule` see this file: it lies in the rule's folder (or below it, with subfolders on)?
fn covers(u: &Usable, rule: &Rule, parent: &str) -> bool {
    parent == u.root || (rule.subfolders && is_inside(parent, &u.root))
}

pub fn plan(rules: &[Rule], facts: &[FileFact], ctx: &PlanContext) -> Plan {
    plan_with_cancel(rules, facts, ctx, &|| false)
}

/// Stop without returning a partial list of moves when the rules change during planning.
pub fn plan_with_cancel(rules: &[Rule], facts: &[FileFact], ctx: &PlanContext, cancelled: &dyn Fn() -> bool) -> Plan {
    let mut out = Plan::default();
    // The protected places, normalized once for the whole run: they do not change while it
    // runs, and every file below is asked about against them.
    let protected = ctx.protected.normed();

    let mut usable: Vec<Usable> = Vec::new();
    for (idx, r) in rules.iter().enumerate() {
        if !r.enabled {
            continue;
        }
        if let Err(p) = r.validate() {
            out.unusable.push((r.id, r.name.clone(), Unusable::Problem(p)));
        } else if !r.folder.is_absolute() {
            out.unusable.push((r.id, r.name.clone(), Unusable::Refused(Refusal::NotAbsolute)));
        } else {
            let root = norm(&r.folder);
            if let Some(why) = protected.refuse_norm(&root, r.subfolders) {
                out.unusable.push((r.id, r.name.clone(), Unusable::Refused(why)));
            } else {
                usable.push(Usable { idx, root, prepared: r.prepare(), dest_root_norm: dest_root(r).map(|d| norm(&d)) });
            }
        }
    }
    // The usable rules of each folder, for the loop check: it asks only about the rules that
    // share the folder a result lands in, not about every rule for every file.
    let mut by_root: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, u) in usable.iter().enumerate() {
        by_root.entry(u.root.as_str()).or_default().push(i);
    }

    // 1. which rule takes which file, and where it wants it
    let fold_names = usable.iter().any(|u| u.prepared.needs_folded());
    let mut cands: Vec<Cand> = Vec::new();
    for (fi, f) in facts.iter().enumerate() {
        if cancelled() {
            return Plan::default();
        }
        if f.hidden || is_partial_download(&f.name) {
            out.ignored += 1;
            continue;
        }
        // The file's path through `norm` once: whether it is the app's own, which folder it
        // sits in, and later whether it already is where the rule wants it.
        let src_norm = norm(&f.path);
        if protected.is_app_file_norm(&src_norm) {
            out.ignored += 1;
            continue;
        }
        let parent = parent_slice(&src_norm);
        let folded = fold_names.then(|| PreparedFact::new(f));
        // only rules of this folder, or of a folder above it with subfolders on, can cover
        // the file: with many rules those are looked up by root instead of scanning every
        // rule. Rule order is the meaning, so candidates are tried in their original order.
        let found = if usable.len() <= 16 {
            usable.iter().enumerate().find(|(_, u)| covers(u, &rules[u.idx], &parent) && u.prepared.matches(f, folded.as_ref(), ctx.now_ms))
        } else {
            let mut candidates: Vec<usize> = Vec::new();
            if let Some(here) = by_root.get(&*parent) {
                candidates.extend_from_slice(here);
            }
            for (at, _) in parent.match_indices(['\\', '/']) {
                if at == 0 {
                    continue;
                }
                if let Some(above) = by_root.get(&parent[..at]) {
                    candidates.extend(above.iter().copied().filter(|&i| rules[usable[i].idx].subfolders));
                }
            }
            if parent.starts_with('/') {
                if let Some(above) = by_root.get("/") {
                    candidates.extend(above.iter().copied().filter(|&i| rules[usable[i].idx].subfolders));
                }
            }
            // a drive root keeps its separator in the root key
            if parent.len() > 3 {
                if let Some(above) = by_root.get(&parent[..3]) {
                    candidates.extend(above.iter().copied().filter(|&i| rules[usable[i].idx].subfolders));
                }
            }
            candidates.sort_unstable();
            candidates.dedup();
            candidates.iter().map(|&i| (i, &usable[i])).find(|(_, u)| covers(u, &rules[u.idx], &parent) && u.prepared.matches(f, folded.as_ref(), ctx.now_ms))
        };
        let Some((ui, u)) = found else { continue };
        let rule = &rules[u.idx];
        if let (Some(target), Some(root)) = (&f.link_target, &u.dest_root_norm)
            && is_inside(&norm(target), root)
        {
            out.ignored += 1;
            continue;
        }
        let dest = wanted(rule, f, ctx);
        let dest_norm = match &dest {
            Ok(Dest::Move(p)) => Some(norm(p)),
            _ => None,
        };
        cands.push(Cand { fact: fi, rule: u.idx, usable: ui, src_norm, dest, dest_norm });
    }

    // 2. loops: would a rule of the same folder take the result again?
    let mut looping: HashSet<usize> = HashSet::new();
    for c in &cands {
        if cancelled() {
            return Plan::default();
        }
        // A rule already known to loop is reported once and makes no steps, so its other
        // files are not cloned and checked again.
        if looping.contains(&c.rule) {
            continue;
        }
        let f = &facts[c.fact];
        let (Ok(Dest::Move(dest)), Some(dest_norm)) = (&c.dest, &c.dest_norm) else { continue };
        if *dest_norm == c.src_norm {
            continue;
        }
        let root = &usable[c.usable].root;
        let dest_dir = parent_slice(dest_norm);
        if !is_inside(&dest_dir, root) {
            continue;
        }
        let mut result = f.clone();
        result.path = dest.clone();
        result.name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        result.kind = (ctx.classify)(&ext_of(&result.name).to_lowercase());
        let folded = fold_names.then(|| PreparedFact::new(&result));
        let again = by_root.get(root.as_str()).into_iter().flatten().any(|&x| {
            let xr = &rules[usable[x].idx];
            (xr.subfolders || &*dest_dir == root.as_str()) && usable[x].prepared.matches(&result, folded.as_ref(), ctx.now_ms)
        });
        if again {
            looping.insert(c.rule);
        }
    }
    let mut looping_sorted: Vec<usize> = looping.iter().copied().collect();
    looping_sorted.sort_unstable();
    for i in looping_sorted {
        out.loops.push((rules[i].id, rules[i].name.clone()));
    }

    // 3. names that are free, in the order of the facts
    let mut taken: HashSet<String> = HashSet::new();
    // The next clash number to try for a destination that has clashed before, so a thousand
    // files wanting one name do not each walk the taken numbers again from the plain name.
    let mut next_clash: HashMap<String, u32> = HashMap::new();
    for c in cands {
        if cancelled() {
            return Plan::default();
        }
        if looping.contains(&c.rule) {
            continue;
        }
        let (rule, f) = (&rules[c.rule], &facts[c.fact]);
        let step = |dest: Dest| Step { source: f.path.clone(), dest, rule_id: rule.id, rule_name: rule.name.clone(), root: rule.folder.clone(), subfolders: rule.subfolders, size: f.size, modified_ms: f.modified_ms };
        let skip = |reason: SkipReason| Skipped { source: f.path.clone(), rule_id: rule.id, rule_name: rule.name.clone(), reason };
        let dest = match c.dest {
            Ok(d) => d,
            Err(reason) => {
                out.skipped.push(skip(reason));
                continue;
            }
        };
        let base = match dest {
            Dest::Recycle => {
                out.steps.push(step(Dest::Recycle));
                continue;
            }
            Dest::Move(p) => p,
        };
        let dest_norm = c.dest_norm.expect("a move destination is normalized when it is planned");
        if dest_norm == c.src_norm {
            out.in_place += 1;
            continue;
        }
        let dir = base.parent().map(Path::to_path_buf).unwrap_or_default();
        if protected.refuse_dest_norm(&parent_slice(&dest_norm)).is_some() {
            out.skipped.push(skip(SkipReason::ProtectedDest));
            continue;
        }
        let name = base.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut dest = base;
        let mut dest_norm = dest_norm;
        let mut n = next_clash.get(&dest_norm).copied().unwrap_or(1);
        // Kept only once a clash makes it worth remembering for the next file.
        let mut base_norm = None;
        if n > 1 {
            base_norm = Some(dest_norm.clone());
            dest = dir.join(numbered_name(&name, n));
            dest_norm = norm(&dest);
        }
        let ok = loop {
            if cancelled() {
                return Plan::default();
            }
            if n > MAX_CLASH {
                break false;
            }
            // A name this plan has taken, or found taken on disk, is not asked about again:
            // the plan is one point-in-time answer, and taken names only accumulate.
            if !taken.contains(&dest_norm) {
                if !(ctx.exists)(&dest) {
                    break true;
                }
                taken.insert(dest_norm.clone());
            }
            if base_norm.is_none() {
                base_norm = Some(dest_norm.clone());
            }
            n += 1;
            if n > MAX_CLASH {
                break false;
            }
            dest = dir.join(numbered_name(&name, n));
            dest_norm = norm(&dest);
        };
        if let Some(base_norm) = base_norm {
            next_clash.insert(base_norm, n + 1);
        }
        if !ok {
            out.skipped.push(skip(SkipReason::TooManyClashes));
            continue;
        }
        if units(&dest.to_string_lossy()) > MAX_PATH_UNITS {
            out.skipped.push(skip(SkipReason::PathTooLong));
            continue;
        }
        taken.insert(dest_norm);
        out.steps.push(step(Dest::Move(dest)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::organize::rule::{Cmp, Condition, DAY_MS, Join, NameOp};

    const DL: &str = r"C:\Users\Ali\Downloads";
    const PICS: &str = r"C:\Users\Ali\Pictures";

    fn classify(ext: &str) -> FileKind {
        match ext {
            "jpg" | "jpeg" | "png" => FileKind::Image,
            "mp4" | "mkv" => FileKind::Video,
            "pdf" | "docx" | "txt" => FileKind::Document,
            "zip" => FileKind::Archive,
            _ => FileKind::Other,
        }
    }

    fn prot() -> ProtectedPaths {
        ProtectedPaths {
            windows: Some(PathBuf::from(r"C:\Windows")),
            program_files: vec![PathBuf::from(r"C:\Program Files")],
            user_profile: Some(PathBuf::from(r"C:\Users\Ali")),
            app_data: vec![PathBuf::from(r"C:\Users\Ali\AppData")],
            app_dirs: vec![PathBuf::from(r"C:\Users\Ali\AppData\Roaming\rustyfiles")],
            app_files: vec![PathBuf::from(r"C:\Users\Ali\Downloads\rustyfiles.exe")],
        }
    }

    /// 2024-03-07 23:30 UTC.
    const T0: i64 = 1_709_854_200_000;

    fn file(dir: &str, name: &str) -> FileFact {
        let mut f = FileFact::new(PathBuf::from(dir).join(name), 1000, T0, T0, classify(&ext_of(name).to_lowercase()));
        f.link_target = None;
        f
    }

    fn rule(id: u32, name: &str, conditions: Vec<Condition>, action: Action) -> Rule {
        Rule { id, name: name.into(), folder: PathBuf::from(DL), conditions, action, ..Rule::default() }
    }

    fn ext(list: &[&str]) -> Condition {
        Condition::Extension { list: list.iter().map(|s| s.to_string()).collect() }
    }

    fn run_with(rules: &[Rule], facts: &[FileFact], existing: &[&str], offset: Option<i32>) -> Plan {
        let existing: HashSet<String> = existing.iter().map(|p| norm(Path::new(p))).collect();
        let exists = move |p: &Path| existing.contains(&norm(p));
        let protected = prot();
        let mut ctx = PlanContext::new(T0 + 40 * DAY_MS, classify, &exists, &protected);
        ctx.offset_secs = offset.or(Some(0));
        plan(rules, facts, &ctx)
    }

    fn run(rules: &[Rule], facts: &[FileFact], existing: &[&str]) -> Plan {
        run_with(rules, facts, existing, None)
    }

    fn moved(p: &Plan) -> Vec<(String, String)> {
        p.steps
            .iter()
            .map(|s| {
                (
                    s.source.to_string_lossy().into_owned(),
                    match &s.dest {
                        Dest::Move(d) => d.to_string_lossy().into_owned(),
                        Dest::Recycle => "<bin>".into(),
                    },
                )
            })
            .collect()
    }

    fn to_pics() -> Action {
        Action::MoveTo { folder: PathBuf::from(PICS) }
    }

    #[test]
    #[cfg(windows)]
    fn cancelling_while_checking_names_stops_the_search_and_discards_earlier_moves() {
        let checks = std::cell::Cell::new(0);
        let exists = |_: &Path| {
            checks.set(checks.get() + 1);
            checks.get() == 2
        };
        let protected = prot();
        let ctx = PlanContext::new(T0, classify, &exists, &protected);
        let rules = [rule(1, "photos", vec![ext(&["jpg"])], to_pics())];
        let facts = [file(DL, "a.jpg"), file(DL, "b.jpg")];
        let plan = plan_with_cancel(&rules, &facts, &ctx, &|| checks.get() >= 2);
        assert_eq!(checks.get(), 2);
        assert!(plan.steps.is_empty());
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn first_matching_enabled_rule_wins() {
        let mut off = rule(1, "kapalı", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from(r"D:\x") });
        off.enabled = false;
        let rules = [
            off,
            rule(2, "resimler", vec![ext(&["jpg", "png"])], to_pics()),
            rule(3, "hepsi", vec![], Action::MoveTo { folder: PathBuf::from(r"D:\Hepsi") }),
        ];
        let p = run(&rules, &[file(DL, "a.JPG"), file(DL, "b.txt")], &[]);
        assert_eq!(
            moved(&p),
            [(format!(r"{DL}\a.JPG"), format!(r"{PICS}\a.JPG")), (format!(r"{DL}\b.txt"), r"D:\Hepsi\b.txt".to_string())]
        );
        assert_eq!(p.steps[0].rule_id, 2);
        assert_eq!(p.steps[1].rule_name, "hepsi");
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_relative_destination_is_taken_from_the_watched_folder() {
        let r = rule(1, "r", vec![ext(&["pdf"])], Action::MoveTo { folder: PathBuf::from("Belgeler") });
        let p = run(&[r], &[file(DL, "a.pdf")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\a.pdf"), format!(r"{DL}\Belgeler\a.pdf"))]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn templates_use_the_modified_date_in_the_chosen_time_zone() {
        let r = rule(1, "r", vec![ext(&["jpg"])], Action::MoveToTemplate { template: format!(r"{PICS}\{{year}}\{{month}}\{{day}}") });
        // 23:30 UTC on the 7th is 02:30 on the 8th in Turkey (+3)
        let p = run_with(std::slice::from_ref(&r), &[file(DL, "a.jpg")], &[], Some(0));
        assert_eq!(moved(&p), [(format!(r"{DL}\a.jpg"), format!(r"{PICS}\2024\03\07\a.jpg"))]);
        let p = run_with(&[r], &[file(DL, "a.jpg")], &[], Some(3 * 3600));
        assert_eq!(moved(&p), [(format!(r"{DL}\a.jpg"), format!(r"{PICS}\2024\03\08\a.jpg"))]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn template_kind_name_and_ext() {
        let mut r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\Arşiv\{kind}\{ext}\{name}".into() });
        r.conditions = vec![ext(&["jpg", "pdf"])];
        let p = run(&[r], &[file(DL, "tatil.jpg"), file(DL, "rapor.pdf")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\tatil.jpg"), r"D:\Arşiv\Images\jpg\tatil\tatil.jpg".to_string()), (format!(r"{DL}\rapor.pdf"), r"D:\Arşiv\Documents\pdf\rapor\rapor.pdf".to_string())]);
        // translated kind names come from the context
        let existing: HashSet<String> = HashSet::new();
        let exists = move |p: &Path| existing.contains(&norm(p));
        let protected = prot();
        let mut ctx = PlanContext::new(0, classify, &exists, &protected);
        ctx.offset_secs = Some(0);
        ctx.kind_labels[FileKind::Image.index()] = "Resimler".into();
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\{kind}".into() });
        let p = plan(&[r], &[file(DL, "a.jpg")], &ctx);
        assert_eq!(moved(&p), [(format!(r"{DL}\a.jpg"), r"D:\Resimler\a.jpg".to_string())]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn rename_by_template() {
        // (the new name must fall out of the rule's reach, or it is a loop: see below)
        let starts = |s: &str| Condition::Name { op: NameOp::StartsWith, text: s.into() };
        let r = rule(1, "r", vec![starts("tatil")], Action::Rename { template: "{year}-{month}-{day} {name}.{ext}".into() });
        let p = run(&[r], &[file(DL, "tatil.JPG")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\tatil.JPG"), format!(r"{DL}\2024-03-07 tatil.JPG"))]);
        // a file in a subfolder is renamed where it is
        let mut r = rule(1, "r", vec![starts("a")], Action::Rename { template: "{year}-{name}.{ext}".into() });
        r.subfolders = true;
        let sub = format!(r"{DL}\tatil");
        let p = run(&[r], &[file(&sub, "a.jpg")], &[]);
        assert_eq!(moved(&p), [(format!(r"{sub}\a.jpg"), format!(r"{sub}\2024-a.jpg"))]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn recycle_is_a_step_without_a_name() {
        let r = rule(1, "eski", vec![Condition::Age { field: crate::organize::rule::TimeField::Modified, cmp: Cmp::Greater, days: 30 }], Action::Recycle);
        let p = run(&[r], &[file(DL, "a.tmpl")], &[]);
        assert_eq!(p.steps.len(), 1);
        assert_eq!(p.steps[0].dest, Dest::Recycle);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn names_are_made_unique_against_the_disk_and_the_plan() {
        let r = rule(1, "r", vec![ext(&["jpg"])], to_pics());
        let facts = [file(DL, "a.jpg"), file(&format!(r"{DL}\eski"), "a.jpg"), file(DL, "b.jpg"), file(&format!(r"{DL}\eski"), "b.jpg"), file(DL, "c.jpg")];
        let mut r = r;
        r.subfolders = true;
        let existing = [format!(r"{PICS}\a.jpg"), format!(r"{PICS}\a (2).jpg"), format!(r"{PICS}\c (2).jpg")];
        let existing: Vec<&str> = existing.iter().map(String::as_str).collect();
        let p = run(&[r], &facts, &existing);
        let dest: Vec<String> = moved(&p).into_iter().map(|(_, d)| d).collect();
        assert_eq!(
            dest,
            [
                format!(r"{PICS}\a (3).jpg"),
                format!(r"{PICS}\a (4).jpg"),
                format!(r"{PICS}\b.jpg"),
                format!(r"{PICS}\b (2).jpg"),
                format!(r"{PICS}\c.jpg"),
            ]
        );
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn same_name_files_keep_the_numbering_and_use_a_gap_on_disk() {
        let mut r = rule(1, "r", vec![ext(&["jpg"])], to_pics());
        r.subfolders = true;
        let facts: Vec<FileFact> = (0..5).map(|i| file(&format!(r"{DL}\alt{i}"), "a.jpg")).collect();
        // the plain name, (2) and (4) are on disk: the gap at (3) is used, then numbering goes on
        let existing = [format!(r"{PICS}\a.jpg"), format!(r"{PICS}\a (2).jpg"), format!(r"{PICS}\a (4).jpg")];
        let existing: Vec<&str> = existing.iter().map(String::as_str).collect();
        let p = run(&[r], &facts, &existing);
        let dest: Vec<String> = moved(&p).into_iter().map(|(_, d)| d).collect();
        assert_eq!(
            dest,
            [
                format!(r"{PICS}\a (3).jpg"),
                format!(r"{PICS}\a (5).jpg"),
                format!(r"{PICS}\a (6).jpg"),
                format!(r"{PICS}\a (7).jpg"),
                format!(r"{PICS}\a (8).jpg"),
            ]
        );
    }

    #[test]
    fn a_template_asks_for_the_date_only_with_a_date_token() {
        assert!(uses_date("{year}-{name}"));
        assert!(uses_date(r"{month}\{day}"));
        assert!(!uses_date("{name}.{ext}"));
        assert!(!uses_date("{kind}"));
        // unknown tokens and an unclosed brace are literal text, as in expand_template
        assert!(!uses_date("{yil} {name}"));
        assert!(!uses_date("{year"));
        assert!(!uses_date("{{year}}"));
        assert!(!uses_date(""));
    }

    #[test]
    fn extensionless_and_dotted_names_are_numbered_sensibly() {
        assert_eq!(numbered_name("foto.jpg", 2), "foto (2).jpg");
        assert_eq!(numbered_name("LICENSE", 3), "LICENSE (3)");
        assert_eq!(numbered_name("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered_name(".gitignore", 2), ".gitignore (2)");
        assert_eq!(numbered_name("İlk Ödev.docx", 12), "İlk Ödev (12).docx");
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn turkish_letters_clash_like_the_file_system_does() {
        let r = rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(r"D:\Hedef") });
        // "ILIK.txt" and "ılık.txt" and "ilik.txt" are one name for the comparison
        let facts = [file(DL, "ILIK.txt"), file(DL, "ılık.TXT")];
        let p = run(&[r], &facts, &[r"D:\Hedef\ilik.txt"]);
        let dest: Vec<String> = moved(&p).into_iter().map(|(_, d)| d).collect();
        assert_eq!(dest, [r"D:\Hedef\ILIK (2).txt".to_string(), r"D:\Hedef\ılık (3).TXT".to_string()]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_file_already_in_place_makes_no_step() {
        let r = rule(1, "r", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from(r"C:\Users\Ali\Downloads") });
        let p = run(&[r], &[file(DL, "a.jpg")], &[&format!(r"{DL}\a.jpg")]);
        assert!(p.steps.is_empty() && p.skipped.is_empty());
        assert_eq!(p.in_place, 1);
        // same place spelled differently
        let r = rule(1, "r", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from("c:/users/ali/DOWNLOADS/") });
        let p = run(&[r], &[file(DL, "a.jpg")], &[&format!(r"{DL}\a.jpg")]);
        assert!(p.steps.is_empty());
        assert_eq!(p.in_place, 1);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn files_outside_the_folder_and_in_subfolders() {
        let r = rule(1, "r", vec![], to_pics());
        let facts = [file(DL, "a.jpg"), file(&format!(r"{DL}\alt"), "b.jpg"), file(r"C:\Users\Ali\Documents", "c.jpg"), file(r"C:\Users\Ali\Downloads2", "d.jpg")];
        let p = run(std::slice::from_ref(&r), &facts, &[]);
        assert_eq!(moved(&p).len(), 1, "{:?}", moved(&p));
        let mut sub = r;
        sub.subfolders = true;
        let p = run(&[sub], &facts, &[]);
        assert_eq!(moved(&p).len(), 2);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn hidden_partial_and_app_files_are_never_touched() {
        let r = rule(1, "hepsi", vec![], to_pics());
        let mut hidden = file(DL, "desktop.ini");
        hidden.hidden = true;
        let facts = [hidden, file(DL, "film.mp4.crdownload"), file(DL, "x.PART"), file(DL, "~$rapor.docx"), file(DL, "iyi.txt")];
        let p = run(&[r], &facts, &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\iyi.txt"), format!(r"{PICS}\iyi.txt"))]);
        assert_eq!(p.ignored, 4);
        // the app's own folder cannot even be watched
        let mut r = rule(1, "hepsi", vec![], to_pics());
        r.folder = PathBuf::from(r"C:\Users\Ali\AppData\Roaming\rustyfiles");
        let p = run(&[r], &[file(r"C:\Users\Ali\AppData\Roaming\rustyfiles", "settings.toml")], &[]);
        assert!(p.steps.is_empty());
        assert!(matches!(p.unusable[0].2, Unusable::Refused(Refusal::AppData)));
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn shortcuts_to_the_destination_stay() {
        let r = rule(1, "r", vec![], to_pics());
        let mut link = file(DL, "Resimler.lnk");
        link.link_target = Some(PathBuf::from(r"C:\Users\Ali\Pictures"));
        let mut inner = file(DL, "Yıl.lnk");
        inner.link_target = Some(PathBuf::from(r"c:\users\ali\pictures\2024"));
        let mut other = file(DL, "Baska.lnk");
        other.link_target = Some(PathBuf::from(r"C:\Users\Ali\Music"));
        let p = run(&[r], &[link, inner, other], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\Baska.lnk"), format!(r"{PICS}\Baska.lnk"))]);
        assert_eq!(p.ignored, 2);
        // a template: the fixed part in front of the first variable is the destination
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: format!(r"{PICS}\{{year}}") });
        let mut link = file(DL, "Resimler.lnk");
        link.link_target = Some(PathBuf::from(PICS));
        let p = run(&[r], &[link], &[]);
        assert!(p.steps.is_empty());
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_rename_that_matches_its_own_rule_loops() {
        // IMG_1.jpg -> Foto_IMG_1.jpg still contains "img"
        let r = rule(1, "önek", vec![Condition::Name { op: NameOp::Contains, text: "img".into() }], Action::Rename { template: "Foto_{name}.{ext}".into() });
        let p = run(&[r], &[file(DL, "IMG_1.jpg")], &[]);
        assert!(p.steps.is_empty());
        assert_eq!(p.loops, [(1, "önek".to_string())]);
        // a rename that leaves the rule's reach is fine
        let r = rule(1, "önek", vec![Condition::Name { op: NameOp::StartsWith, text: "img".into() }], Action::Rename { template: "Foto_{name}.{ext}".into() });
        let p = run(&[r], &[file(DL, "IMG_1.jpg")], &[]);
        assert_eq!(p.steps.len(), 1);
        assert!(p.loops.is_empty());
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_looping_rule_over_many_files_is_reported_once_and_makes_no_steps() {
        let r = rule(1, "önek", vec![Condition::Name { op: NameOp::Contains, text: "img".into() }], Action::Rename { template: "Foto_{name}.{ext}".into() });
        let facts: Vec<FileFact> = (0..1_000).map(|i| file(DL, &format!("IMG_{i}.jpg"))).collect();
        let p = run(&[r], &facts, &[]);
        assert!(p.steps.is_empty());
        assert_eq!(p.loops, [(1, "önek".to_string())]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_destination_inside_the_folder_loops_only_when_it_would_be_seen_again() {
        let inside = Action::MoveTo { folder: PathBuf::from("Resimler") };
        // subfolders off: Downloads\Resimler is not looked at
        let r = rule(1, "r", vec![ext(&["jpg"])], inside.clone());
        let p = run(&[r], &[file(DL, "a.jpg")], &[]);
        assert_eq!(p.steps.len(), 1);
        assert!(p.loops.is_empty());
        // subfolders on: it is, and the rule matches it again
        let mut r = rule(1, "r", vec![ext(&["jpg"])], inside.clone());
        r.subfolders = true;
        let p = run(&[r], &[file(DL, "a.jpg"), file(DL, "b.jpg")], &[]);
        assert!(p.steps.is_empty());
        assert_eq!(p.loops.len(), 1);
        // subfolders on, but the result matches no rule of the folder: allowed (the new name no
        // longer starts with "a")
        let mut r = rule(1, "r", vec![Condition::Name { op: NameOp::StartsWith, text: "a".into() }], Action::Rename { template: "b_{name}.{ext}".into() });
        r.subfolders = true;
        let mut other = rule(2, "başka", vec![ext(&["zip"])], Action::Recycle);
        other.subfolders = true;
        let p = run(&[r.clone(), other], &[file(DL, "a.jpg")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\a.jpg"), format!(r"{DL}\b_a.jpg"))]);
        // a different rule of the same folder that sees the result is a loop too
        let mut other = rule(2, "başka", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from(r"D:\x") });
        other.subfolders = true;
        let p = run(&[r, other], &[file(DL, "a.jpg")], &[]);
        assert_eq!(p.loops, [(1, "r".to_string())]);
        assert!(p.steps.is_empty());
        // a rule that lands outside the folder never loops
        let mut r = rule(1, "r", vec![ext(&["jpg"])], to_pics());
        r.subfolders = true;
        let p = run(&[r], &[file(DL, "a.jpg")], &[]);
        assert_eq!(p.steps.len(), 1);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_rule_in_another_folder_does_not_count_for_the_loop_check() {
        let r = rule(1, "r", vec![ext(&["jpg"])], to_pics());
        let mut other = rule(2, "resim klasörü", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from(r"D:\x") });
        other.folder = PathBuf::from(PICS);
        other.subfolders = true;
        let p = run(&[r, other], &[file(DL, "a.jpg")], &[]);
        assert_eq!(p.steps.len(), 1);
        assert!(p.loops.is_empty());
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn very_long_names_keep_their_extension_when_numbered() {
        let long = "ğ".repeat(250);
        let name = format!("{long}.jpg");
        let n2 = numbered_name(&name, 2);
        assert!(n2.encode_utf16().count() <= MAX_NAME_UNITS, "{}", n2.encode_utf16().count());
        assert!(n2.ends_with(" (2).jpg"));
        assert!(n2.starts_with("ğğğ"));
        // through the plan
        let name = format!("{}.jpg", "ğ".repeat(240));
        let r = rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(r"D:\H") });
        let dest_existing = format!(r"D:\H\{name}");
        let p = run(&[r], &[file(DL, &name)], &[&dest_existing]);
        let Dest::Move(d) = &p.steps[0].dest else { panic!() };
        let n = d.file_name().unwrap().to_string_lossy().into_owned();
        assert!(n.encode_utf16().count() <= MAX_NAME_UNITS && n.ends_with(" (2).jpg"), "{n}");
        // names made of surrogate pairs are cut between characters, never inside one
        let emoji = format!("{}.txt", "😀".repeat(130));
        let n3 = numbered_name(&emoji, 2);
        assert!(n3.encode_utf16().count() <= MAX_NAME_UNITS);
        assert!(n3.ends_with(" (2).txt"));
    }

    #[test]
    fn a_path_past_the_extended_limit_is_skipped_not_made() {
        let root = if cfg!(windows) { r"C:\Users\Ali\Downloads" } else { "/data/Downloads" };
        let deep = format!("{root}/{}", "klasör/".repeat(5_000));
        assert!(units(&deep) > MAX_PATH_UNITS, "the test path is past the limit");
        let r = Rule { folder: PathBuf::from(root), ..rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(deep) }) };
        let p = run(&[r], &[file(root, "a.jpg")], &[]);
        assert!(p.steps.is_empty());
        assert_eq!(p.skipped.len(), 1);
        assert_eq!(p.skipped[0].reason, SkipReason::PathTooLong);
        // a path of an ordinary length is fine
        let ok_dir = format!("{root}/{}", "a".repeat(200));
        let r = Rule { folder: PathBuf::from(root), ..rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(ok_dir) }) };
        assert_eq!(run(&[r], &[file(root, "a.jpg")], &[]).steps.len(), 1);
    }

    /// Issue 2649: a destination past Explorer's 260-character cap is still planned. The organizer
    /// moves files with its own engine, which asks Windows for the path in the `\\?\` form.
    #[test]
    fn a_long_destination_is_planned_not_skipped() {
        let root = if cfg!(windows) { r"C:\Users\Ali\Downloads" } else { "/data/Downloads" };
        let deep = format!("{root}/{}", "uzun/".repeat(60));
        assert!(units(&deep) > 259, "the test path is past Explorer's cap");
        let r = Rule { folder: PathBuf::from(root), ..rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(&deep) }) };
        let p = run(&[r], &[file(root, "a.jpg")], &[]);
        assert_eq!(p.steps.len(), 1, "{p:?}");
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn trailing_dots_and_spaces_from_templates_are_trimmed() {
        // no extension: "{name}.{ext}" would end with a dot
        let r = rule(1, "r", vec![Condition::Name { op: NameOp::StartsWith, text: "read".into() }], Action::Rename { template: "yeni {name}.{ext}".into() });
        let p = run(&[r], &[file(DL, "README")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\README"), format!(r"{DL}\yeni README"))]);
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\Arşiv\{name}. \x".into() });
        let p = run(&[r], &[file(DL, "tatil.jpg")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\tatil.jpg"), r"D:\Arşiv\tatil\x\tatil.jpg".to_string())]);
        // a name with a trailing dot that already exists stays as it is when only moved
        let r = rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(r"D:\H") });
        let p = run(&[r], &[file(DL, "garip.")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\garip."), r"D:\H\garip.".to_string())]);
        // values that go into a name never bring a separator or a forbidden character
        let r = rule(1, "r", vec![], Action::Rename { template: "{name}.{ext}".into() });
        assert_eq!(run(&[r], &[file(DL, "a.jpg")], &[]).in_place, 1);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn reserved_device_names_are_skipped() {
        // a file called nul.txt (it can exist through a \\?\ path) must not make a folder "nul"
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\{name}".into() });
        let p = run(&[r], &[file(DL, "nul.txt"), file(DL, "ok.txt"), file(DL, "COM1")], &[]);
        assert_eq!(moved(&p), [(format!(r"{DL}\ok.txt"), r"D:\ok\ok.txt".to_string())]);
        assert_eq!(p.skipped.len(), 2);
        assert!(p.skipped.iter().all(|s| s.reason == SkipReason::InvalidName));
        let r = rule(1, "r", vec![ext(&["txt"])], Action::Rename { template: "{ext}".into() });
        // "txt" is fine; "nul" as a template is refused when the rule is checked
        assert!(run(&[r], &[file(DL, "a.txt")], &[]).steps.len() == 1);
        let r = rule(1, "r", vec![], Action::Rename { template: "con".into() });
        let p = run(&[r], &[file(DL, "a.txt")], &[]);
        assert!(p.steps.is_empty());
        assert!(matches!(p.unusable[0].2, Unusable::Problem(RuleProblem::BadTemplate)));
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_file_without_a_date_cannot_go_to_a_dated_folder() {
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\{year}".into() });
        let mut f = file(DL, "a.jpg");
        f.modified_ms = 0;
        f.created_ms = 0;
        let p = run(std::slice::from_ref(&r), &[f.clone()], &[]);
        assert_eq!(p.skipped[0].reason, SkipReason::NoDate);
        // the created time stands in for a missing modified time
        f.created_ms = T0;
        assert_eq!(moved(&run(&[r.clone()], &[f.clone()], &[])), [(format!(r"{DL}\a.jpg"), r"D:\2024\a.jpg".to_string())]);
        // before 1970 is a real date (issue 2615), not a missing one: 1965-06-15 12:00 UTC
        f.modified_ms = -143_467_200_000;
        f.created_ms = 0;
        assert_eq!(moved(&run(&[r], &[f], &[])), [(format!(r"{DL}\a.jpg"), r"D:\1965\a.jpg".to_string())]);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn unusable_rules_are_reported_and_left_out() {
        let mut bad = rule(1, "adsız dizin", vec![], Action::MoveTo { folder: PathBuf::new() });
        bad.name = "kötü".into();
        let mut root = rule(2, "kök", vec![], to_pics());
        root.folder = PathBuf::from(r"C:\");
        let good = rule(3, "iyi", vec![], to_pics());
        let p = run(&[bad, root, good], &[file(DL, "a.jpg")], &[]);
        assert_eq!(p.steps.len(), 1);
        assert_eq!(p.steps[0].rule_id, 3);
        assert_eq!(p.unusable.len(), 2);
        assert!(matches!(p.unusable[0].2, Unusable::Problem(RuleProblem::NoDestination)));
        assert!(matches!(p.unusable[1].2, Unusable::Refused(Refusal::DriveRoot)));
        // a disabled broken rule is not reported
        let mut off = rule(4, "kapalı", vec![], Action::MoveTo { folder: PathBuf::new() });
        off.enabled = false;
        assert!(run(&[off], &[], &[]).unusable.is_empty());
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn any_join_and_kind_conditions() {
        let mut r = rule(1, "medya", vec![Condition::Kind { kinds: vec![FileKind::Image, FileKind::Video] }, Condition::Name { op: NameOp::EndsWith, text: ".zip".into() }], to_pics());
        r.join = Join::Any;
        let p = run(&[r], &[file(DL, "a.png"), file(DL, "b.mkv"), file(DL, "c.zip"), file(DL, "d.txt")], &[]);
        assert_eq!(p.steps.len(), 3);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn the_live_example_shows_the_destination_without_conditions_or_loops() {
        let exists = |_: &Path| true;
        let protected = prot();
        let mut ctx = PlanContext::new(T0, classify, &exists, &protected);
        ctx.offset_secs = Some(0);
        // conditions that would not match, a rename that would loop, names that exist: none of it matters here
        let r = rule(1, "r", vec![ext(&["zip"])], Action::Rename { template: "{year}-{name}.{ext}".into() });
        assert_eq!(preview_dest(&r, &file(DL, "a.jpg"), &ctx), Ok(Dest::Move(PathBuf::from(format!(r"{DL}\2024-a.jpg")))));
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: format!(r"{PICS}\{{year}}\{{month}}") });
        assert_eq!(preview_dest(&r, &file(DL, "a.jpg"), &ctx), Ok(Dest::Move(PathBuf::from(format!(r"{PICS}\2024\03\a.jpg")))));
        let r = rule(1, "r", vec![], Action::Recycle);
        assert_eq!(preview_dest(&r, &file(DL, "a.jpg"), &ctx), Ok(Dest::Recycle));
        // (past the extended-length limit, issue 2649: a path over Explorer's 260 is fine now)
        let deep = format!(r"D:\{}", "klasör\\".repeat(4700));
        let r = rule(1, "r", vec![], Action::MoveTo { folder: PathBuf::from(deep) });
        assert_eq!(preview_dest(&r, &file(DL, "a.jpg"), &ctx), Err(SkipReason::PathTooLong));
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"D:\{name}".into() });
        assert_eq!(preview_dest(&r, &file(DL, "nul.txt"), &ctx), Err(SkipReason::InvalidName));
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn files_are_not_sent_into_protected_places() {
        for dest in [r"C:\Windows\Temp", r"C:\Program Files\Foo", r"C:\Users\Ali\AppData\Roaming\Foo", r"C:\Users\Ali\AppData\Roaming\rustyfiles\x"] {
            let r = rule(1, "r", vec![ext(&["jpg"])], Action::MoveTo { folder: PathBuf::from(dest) });
            let p = run(&[r], &[file(DL, "a.jpg")], &[]);
            assert!(p.steps.is_empty(), "{dest}");
            assert_eq!(p.skipped.len(), 1, "{dest}");
            assert_eq!(p.skipped[0].reason, SkipReason::ProtectedDest);
        }
        // a template that lands there is caught too
        let r = rule(1, "r", vec![], Action::MoveToTemplate { template: r"C:\Windows\{year}".into() });
        assert_eq!(run(&[r], &[file(DL, "a.jpg")], &[]).skipped[0].reason, SkipReason::ProtectedDest);
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn a_step_remembers_how_the_file_looked() {
        let r = rule(1, "r", vec![], to_pics());
        let mut f = file(DL, "a.jpg");
        f.size = 4321;
        let p = run(&[r], &[f], &[]);
        assert_eq!((p.steps[0].size, p.steps[0].modified_ms), (4321, T0));
    }

    #[test]

    #[cfg_attr(not(windows), ignore = "Windows paths and APIs; a Unix test comes when the Mac port uses this")]
    fn many_files_stay_cheap() {
        let r = rule(1, "r", vec![ext(&["jpg"])], Action::MoveToTemplate { template: format!(r"{PICS}\{{year}}\{{month}}") });
        let facts: Vec<FileFact> = (0..20_000).map(|i| file(DL, &format!("foto {i}.jpg"))).collect();
        let t = std::time::Instant::now();
        let p = run(&[r], &facts, &[]);
        assert_eq!(p.steps.len(), 20_000);
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
    }
}
