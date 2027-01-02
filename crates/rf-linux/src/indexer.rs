//! KDE owns and updates its index. Only global searches use it: coverage of a
//! particular folder is not guaranteed, so a folder search still walks the disk.
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State { Building, Ready, Failed }

static STATUS: AtomicU8 = AtomicU8::new(0);
static EXCLUDED: parking_lot::RwLock<Vec<PathBuf>> = parking_lot::RwLock::new(Vec::new());

pub(crate) fn set_excluded(dirs: &[PathBuf]) { *EXCLUDED.write() = dirs.to_vec(); }

pub fn start(_roots: Vec<PathBuf>, _dir: PathBuf) {
    let ready = crate::on_path("baloosearch6") && crate::on_path("timeout");
    STATUS.store(if ready { 1 } else { 2 }, Ordering::Release);
}
/// (KDE's index follows the drives itself)
pub fn drives_arrived(_letters: &[char], _roots: Vec<PathBuf>, _dir: &Path) {}
pub fn stop() { STATUS.store(0, Ordering::Release); }
/// (the index is KDE's: no saved one of ours goes out of date)
pub fn forget_made_otherwise(_dir: &Path, _left_out: &[String]) {}
pub fn running() -> bool { STATUS.load(Ordering::Acquire) == 1 }

pub fn status() -> Vec<(PathBuf, State, usize, usize)> {
    let state = match STATUS.load(Ordering::Acquire) {
        1 => State::Ready,
        2 => State::Failed,
        _ => return Vec::new(),
    };
    // The empty root is Home's all-indexed-files search, never a filesystem root.
    vec![(PathBuf::new(), state, 0, 0)]
}

pub fn local_roots(_hard_drives: bool) -> Vec<PathBuf> { Vec::new() }
pub fn roots_for_letters(_letters: &[String]) -> Vec<PathBuf> { Vec::new() }
pub fn entries_so_far() -> Vec<(PathBuf, usize)> { Vec::new() }
pub fn release_drive(_letter: char) -> usize { 0 }
pub fn wake() {}

// Pass one literal word to Baloo. Its query operators and glob syntax differ
// from RustyFiles, so check the full expression again using the normal matcher.
fn term(pattern: &str) -> Option<&str> {
    pattern.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty() && !matches!(*s, "AND" | "OR"))
        .max_by_key(|s| s.len())
}

fn terms(pattern: &str) -> Vec<String> {
    let filter = rf_core::namefilter::parse(pattern);
    if let Some(word) = term(&filter.name) {
        return vec![word.to_owned()];
    }
    // A kind such as video expands to several extensions. Picking just one
    // would prevent the matcher from ever seeing the other formats.
    let mut words = Vec::new();
    for word in filter.exts.iter().filter_map(|ext| term(ext)).take(64) {
        if !words.is_empty() { words.push("OR".into()); }
        words.push(word.to_owned());
    }
    words
}

fn visible(path: &Path, hidden: bool, excluded: &[PathBuf]) -> bool {
    path.is_absolute() && !excluded.iter().any(|dir| path.starts_with(dir))
        && path.components().all(|c| match c {
            Component::RootDir => true,
            Component::Normal(name) => hidden || !name.as_encoded_bytes().starts_with(b"."),
            _ => false,
        })
}

fn candidates(pattern: &str, under: &Path, hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
    if !under.as_os_str().is_empty() || !running() { return None; }
    if max == 0 { return Some(Vec::new()); }
    let words = terms(pattern);
    if words.is_empty() { return Some(Vec::new()); }
    // A stalled index must not tie up a search worker on each keystroke.
    let limit = max.saturating_mul(4).clamp(128, 4096);
    let output = Command::new("timeout")
        .args(["-k", "0.2s", "1s", "baloosearch6", "--scope", "filename", "-l"])
        .arg(limit.to_string()).arg("--").args(words)
        .stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !output.status.success() { return None; }
    let excluded = EXCLUDED.read();
    let mut paths = Vec::new();
    for line in output.stdout.split(|b| *b == b'\n') {
        let Ok(name) = std::str::from_utf8(line) else { continue };
        let path = Path::new(name);
        if visible(path, hidden, &excluded) && path.file_name().is_some() {
            paths.push(path.to_owned());
        }
    }
    Some(paths)
}

pub fn search(query: &str, under: &Path, hidden: bool, max: usize) -> Option<Vec<PathBuf>> {
    let matches = crate::search::name_matcher(query);
    Some(candidates(query, under, hidden, max)?.into_iter()
        .filter(|p| p.file_name().and_then(|s| s.to_str()).is_some_and(&matches))
        .take(max).collect())
}

type Rank<'a> = &'a (dyn Fn(&str) -> Option<i32> + Sync);

pub fn search_ranked(query: &str, under: &Path, hidden: bool, max: usize, rank: Rank<'_>) -> Option<Vec<(i32, PathBuf)>> {
    Some(search_ranked_entries(query, under, hidden, false, max, rank)?.into_iter()
        .map(|(score, path, _)| (score, path)).collect())
}

/// Baloo answers for whole words only, so there is no list of names here to compare with one that is nearly right.
pub fn search_every_name(_under: &Path, _hidden: bool, _max: usize, _rank: Rank<'_>) -> Option<Vec<(i32, PathBuf)>> {
    None
}

pub fn search_ranked_entries(pattern: &str, under: &Path, hidden: bool, dirs_only: bool, max: usize, rank: Rank<'_>) -> Option<Vec<(i32, PathBuf, bool)>> {
    let glob = pattern.contains(['*', '?']).then(|| crate::search::name_matcher(pattern));
    let mut hits: Vec<_> = candidates(pattern, under, hidden, max)?.into_iter().filter_map(|path| {
        let name = path.file_name()?.to_str()?;
        if glob.as_ref().is_some_and(|matches| !matches(name)) { return None; }
        Some((rank(name)?, path))
    }).collect();
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    Some(hits.into_iter().filter_map(|(score, path)| {
        let dir = path.metadata().ok()?.is_dir();
        (!dirs_only || dir).then_some((score, path, dir))
    }).take(max).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_folder_search_never_claims_index_coverage() {
        assert!(search("report", Path::new("/tmp"), false, 10).is_none());
    }

    #[test]
    fn baloo_gets_a_literal_word_even_for_a_glob() {
        assert_eq!(term("*.pdf"), Some("pdf"));
        assert_eq!(term("--ação?.md"), Some("ação"));
        assert_eq!(term("*?"), None);
        assert_eq!(terms("ext:png,jpg"), ["png", "OR", "jpg"]);
        assert_eq!(terms("cat -ext:jpeg"), ["cat"]);
        assert_eq!(terms("ext"), ["ext"]);
    }

    #[test]
    fn filter_hidden_ancestors_and_excluded_trees() {
        let excluded = [PathBuf::from("/home/u/cache")];
        for name in ["/home/u/.a/x", "/home/u/cache/x", "/home/u/../x", "relative"] {
            assert!(!visible(Path::new(name), false, &excluded));
        }
        assert!(visible(Path::new("/home/u/.a/x"), true, &excluded));
        assert!(visible(Path::new("/home/u/cache2/x"), false, &excluded));
    }
}
