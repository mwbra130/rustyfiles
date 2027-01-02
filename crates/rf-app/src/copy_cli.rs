//! `rustyfiles copy <items...> --to <folder> [--exists keep|skip|replace]`: files and folders copied from a terminal or a script by the
//! app's own copy engine (`rf_win::fastcopy`), as a paste does it. No window of ours and no settings: it prints one line where the
//! caller reads (`state_api::write_out`), and exits 0 when everything was copied (or skipped as asked), 1 when something was not (a path
//! that is not there, or a copy cut short: the line names what is missing), 2 for a command it cannot read (with the usage).

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rf_win::fastcopy::Resolve;
#[cfg(windows)]
use rf_win::fastcopy::Junctions;
use rf_win::fileops::{NoRoom, Tracker, Transfer};

pub const ARG: &str = "copy";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub struct Job {
    pub items: Vec<PathBuf>,
    pub to: PathBuf,
    /// What happens to a file whose name is taken at the destination (folders merge).
    pub exists: Resolve,
    #[cfg(windows)]
    pub junctions: Option<Junctions>,
}

const USAGE: &str = "usage: rustyfiles copy <files or folders...> --to <folder> [--exists keep|skip|replace]
   each item arrives in <folder> under its own name; <folder> is made when it is not there, and folders of one name merge
   --exists: a file whose name is taken is kept beside the one there under a new name (keep, the default), left out (skip), or replaces it (replace)";

/// Reads the words after `copy`.
pub fn parse(args: &[String]) -> Result<Job, String> {
    let (mut items, mut to, mut exists) = (Vec::new(), None, Resolve::KeepBoth);
    #[cfg(windows)]
    let mut junctions = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().cloned().ok_or(format!("{name} needs a value"));
        match a.as_str() {
            "--to" => {
                let v = value("--to")?;
                if v.is_empty() || to.replace(PathBuf::from(v)).is_some() {
                    return Err("--to takes one folder, once".into());
                }
            }
            "--exists" => {
                exists = match value("--exists")?.as_str() {
                    "keep" => Resolve::KeepBoth,
                    "skip" => Resolve::Skip,
                    "replace" => Resolve::Replace,
                    v => return Err(format!("--exists is keep, skip or replace, not {v}")),
                }
            }
            #[cfg(windows)]
            "--junctions" => {
                if junctions.is_some() {
                    return Err("give --junctions only once".into());
                }
                junctions = Some(match value("--junctions")?.as_str() {
                    "shell" => None,
                    "skip" => Some(Junctions::Skip),
                    "fail" => Some(Junctions::Fail),
                    "keep" => Some(Junctions::Keep),
                    v => return Err(format!("--junctions is shell, skip, fail or keep, not {v}")),
                });
            }
            _ if a.starts_with("--") => return Err(format!("unknown option {a}")),
            "" => return Err("an item's name is empty".into()),
            _ => items.push(PathBuf::from(a)),
        }
    }
    let to = to.ok_or("--to is missing")?;
    if items.is_empty() {
        return Err("no files or folders given".into());
    }
    Ok(Job {
        items, to, exists,
        #[cfg(windows)]
        junctions: junctions.flatten(),
    })
}

/// Runs `rustyfiles copy …` (the words after `copy`). The exit code.
pub fn run(args: &[String]) -> i32 {
    let job = match parse(args) {
        Ok(job) => job,
        Err(why) => {
            let links = if cfg!(windows) {
                "\n   --junctions shell (default) lets Windows copy folders with links. Use skip to leave out and list junctions, or fail to stop before copying.\n   --junctions keep needs a new or empty destination. Each junction points to its original target, even inside the source."
            } else { "" };
            crate::state_api::write_out(&format!("{why}\n{USAGE}{links}"));
            return 2;
        }
    };
    // (what the engine leaves over goes to the shell's: the same guards as the app's own start, which this command comes before)
    rf_win::fp_guard::install();
    rf_win::shell::suppress_critical_error_dialogs();
    let (code, line) = match copy(&job) {
        Ok(line) => (0, line),
        Err(e) => (1, format!("{e:#}")),
    };
    crate::state_api::write_out(&line);
    code
}

/// Copies and says what was done in one line.
fn copy(job: &Job) -> anyhow::Result<String> {
    // relative names are the terminal's folder's; the engine takes whole paths only
    let to = std::path::absolute(&job.to)?;
    let mut items = whole_paths(&job.items)?;
    #[cfg(windows)]
    let use_shell = job.junctions.is_none();
    #[cfg(not(windows))]
    let use_shell = true;
    #[cfg(windows)]
    if !use_shell {
        // The plan and the check below must agree on the names of skipped junctions, including an 8.3 name.
        items = rf_win::wide::long_names(&items);
    }
    // (nothing is written before every path is known to be good: a mistyped name must not leave half a copy)
    anyhow::ensure!(!to.exists() || to.is_dir(), "{}: not a folder", to.display());
    anyhow::ensure!(to.ancestors().any(Path::is_dir), "not found: {}", to.display());

    let skipped = Arc::new(AtomicUsize::new(0));
    // An item that lies in that folder already is its own name's owner: the engine would put a copy beside it, whatever `--exists` says
    let mut in_place = 0;
    if use_shell && job.exists != Resolve::KeepBoth {
        let all = items.len();
        // (asked of the disk: "D:\Foo" and "d:\foo" are one folder)
        let there = to.canonicalize().ok();
        items.retain(|p| there.is_none() || p.parent().and_then(|d| d.canonicalize().ok()) != there);
        in_place = all - items.len();
        if items.is_empty() {
            return Ok(format!("{}: everything is there already", to.display()));
        }
    }
    let full = Arc::new(AtomicBool::new(false));
    let mut tracker = Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false)));
    let (exists, count) = (job.exists.clone(), skipped.clone());
    tracker.ask = Some(Box::new(move |clashes| {
        if exists == Resolve::Skip {
            count.fetch_add(clashes.len(), Ordering::Relaxed);
        }
        Some(vec![exists.clone(); clashes.len()])
    }));
    // nobody is there to be asked: a copy that does not fit is not started
    let no_room = full.clone();
    tracker.no_room = Some(Box::new(move |_, _, _| {
        no_room.store(true, Ordering::Relaxed);
        NoRoom::Cancel
    }));

    let tracker = Arc::new(tracker);
    let ordinary = || rf_win::fastcopy::transfer(Transfer::Copy, &items, &to, tracker.clone());
    #[cfg(windows)]
    let (done, omitted) = match job.junctions {
        Some(how) => {
            let result = rf_win::fastcopy::copy_with_junctions(&items, &to, tracker.clone(), how);
            anyhow::ensure!(!full.load(Ordering::Relaxed), "{}: not enough free space, nothing was copied", to.display());
            (Ok(true), result?)
        }
        None => (ordinary(), BTreeSet::new()),
    };
    #[cfg(not(windows))]
    let (done, omitted) = (ordinary(), BTreeSet::new());
    anyhow::ensure!(!full.load(Ordering::Relaxed), "{}: not enough free space, nothing was copied", to.display());
    // What arrived is looked at, not only what the engine says: a file it hands to Windows' engine can fail there without a word
    // Two folders can have the same name (#2212). Keep both can also choose a new name inside a merged folder.
    let mut renamed = HashMap::<PathBuf, Vec<PathBuf>>::new();
    for (from, made) in std::mem::take(&mut *tracker.results.lock().unwrap()) {
        if from.file_name() != made.file_name() {
            renamed.entry(from).or_default().push(made);
        }
    }
    let mut lost = Vec::new();
    for from in &items {
        missing(from, &to.join(from.file_name().unwrap_or_default()), &omitted, &mut renamed, &mut lost);
    }
    let names = if lost.is_empty() { String::new() } else { format!(", not copied: {}", listed(&lost)) };
    match done {
        Err(e) => anyhow::bail!("{}: {e:#}{names}", to.display()),
        Ok(done) => anyhow::ensure!(done && lost.is_empty(), "{}: the copy was cut short{names}", to.display()),
    }
    let what = if let [one] = items.as_slice() { one.display().to_string() } else { format!("{} items", items.len()) };
    let left = match skipped.load(Ordering::Relaxed) + in_place {
        0 => String::new(),
        n => format!(" ({n} already there, skipped)"),
    };
    let mut line = format!("{what} -> {}{left}", to.display());
    if !omitted.is_empty() {
        if items.iter().all(|item| omitted.contains(item)) {
            line = "Nothing copied".into();
        }
        line.push_str(&format!(". Skipped junctions ({}): {}", omitted.len(), omitted.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")));
    }
    Ok(line)
}

/// The whole paths of the items to copy. Each has to be there, or every one that is not is named, and to have a name to arrive under
/// (a drive's root has none).
fn whole_paths(items: &[PathBuf]) -> anyhow::Result<Vec<PathBuf>> {
    let (mut found, mut gone) = (Vec::new(), Vec::new());
    for p in items {
        let whole = std::path::absolute(p)?;
        anyhow::ensure!(whole.file_name().is_some(), "{}: a whole drive cannot be copied", whole.display());
        match std::fs::symlink_metadata(&whole) {
            Ok(_) => found.push(whole),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => gone.push(whole),
            Err(e) => anyhow::bail!("{}: {e}", whole.display()),
        }
    }
    anyhow::ensure!(gone.is_empty(), "not found: {}", listed(&gone));
    Ok(found)
}

/// Check the name actually chosen when one was reported. A folder merge can report only its children.
fn missing(from: &Path, to: &Path, omitted: &BTreeSet<PathBuf>, renamed: &mut HashMap<PathBuf, Vec<PathBuf>>, lost: &mut Vec<PathBuf>) {
    if omitted.contains(from) {
        return;
    }
    // A source can be selected twice, or on its own and inside a selected folder. Match one copy under this parent.
    let made = renamed.get_mut(from).and_then(|copies| {
        let i = copies.iter().position(|p| p.parent() == to.parent())?;
        Some(copies.swap_remove(i))
    });
    let to = made.as_deref().unwrap_or(to);
    let Ok(there) = std::fs::symlink_metadata(from) else { return lost.push(from.to_path_buf()) };
    if std::fs::symlink_metadata(to).is_err() {
        return lost.push(from.to_path_buf());
    }
    if there.is_dir() && !there.file_type().is_symlink() && to.is_dir() {
        let Ok(inside) = std::fs::read_dir(from) else { return lost.push(from.to_path_buf()) };
        for entry in inside.flatten() {
            missing(&entry.path(), &to.join(entry.file_name()), omitted, renamed, lost);
        }
    }
}

/// The paths in one line, the first five by name.
fn listed(paths: &[PathBuf]) -> String {
    let names = paths.iter().take(5).map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    if paths.len() > 5 { format!("{names} and {} more", paths.len() - 5) } else { names }
}

#[cfg(test)]
mod tests {
    use super::{Job, copy, listed, missing, parse};
    use rf_win::fastcopy::Resolve;
    use std::path::PathBuf;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_command_line_is_read() {
        let job = parse(&words(&["a b.txt", "docs", "--to", "new place"])).unwrap();
        assert_eq!(job, Job {
            items: vec![PathBuf::from("a b.txt"), PathBuf::from("docs")], to: PathBuf::from("new place"), exists: Resolve::KeepBoth,
            #[cfg(windows)]
            junctions: None,
        });
        for (word, exists) in [("keep", Resolve::KeepBoth), ("skip", Resolve::Skip), ("replace", Resolve::Replace)] {
            assert_eq!(parse(&words(&["--exists", word, "--to", "d", "a"])).unwrap().exists, exists);
        }
        for bad in [&["a"][..], &["--to", "d"], &["a", "--to"], &["a", "--to", ""], &["a", "--to", "d", "--to", "e"], &["", "--to", "d"], &["a", "--to", "d", "--exists", "ask"], &["a", "--to", "d", "--move"]] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn what_a_cut_short_copy_left_out_is_found() {
        let root = std::env::temp_dir().join(format!("rf-copy-cli-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        for dir in [from.join("sub"), from.join("whole"), to.join("sub")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for file in [from.join("sub").join("a"), from.join("sub").join("b"), from.join("whole").join("c"), to.join("sub").join("a")] {
            std::fs::write(file, "x").unwrap();
        }
        let mut lost = Vec::new();
        missing(&from, &to, &Default::default(), &mut Default::default(), &mut lost);
        lost.sort();
        assert_eq!(lost, [from.join("sub").join("b"), from.join("whole")]);
        assert_eq!(listed(&vec![PathBuf::from("x"); 7]), "x, x, x, x, x and 2 more");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn two_folders_named_alike_are_checked_under_the_names_they_received() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("rf-copy-two-folders-{}", std::process::id()));
        let (left, right, to) = (root.join("left/data"), root.join("right/data"), root.join("out"));
        for folder in [&left, &right] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(left.join("first"), "one").unwrap();
        fs::write(right.join("second"), "two").unwrap();
        let job = parse(&words(&[left.to_str().unwrap(), right.to_str().unwrap(), "--to", to.to_str().unwrap()])).unwrap();
        copy(&job).unwrap();
        let other = to.join("data (2)");
        assert_eq!(fs::read_to_string(to.join("data/first")).unwrap(), "one");
        assert_eq!(fs::read_to_string(other.join("second")).unwrap(), "two");

        // Even a file matching the original name is no substitute for the one missing under the new name.
        fs::write(to.join("data/second"), "old").unwrap();
        fs::remove_file(other.join("second")).unwrap();
        let separate = to.join("nested/data (2)");
        fs::create_dir_all(&separate).unwrap();
        fs::write(separate.join("second"), "two").unwrap();
        let mut renamed = [(right.clone(), vec![separate, other])].into_iter().collect();
        let mut lost = Vec::new();
        missing(&right, &to.join("data"), &Default::default(), &mut renamed, &mut lost);
        assert_eq!(lost, vec![right.join("second")]);
        lost.clear();
        missing(&right, &to.join("nested/data"), &Default::default(), &mut renamed, &mut lost);
        assert!(lost.is_empty(), "the other parent keeps its own copy");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn the_copy_command_leaves_junctions_to_windows_unless_asked() {
        use rf_win::fastcopy::Junctions::*;
        for (word, how) in [("shell", None), ("skip", Some(Skip)), ("fail", Some(Fail)), ("keep", Some(Keep))] {
            assert_eq!(parse(&words(&["a", "--to", "d", "--junctions", word])).unwrap().junctions, how);
        }
        for bad in [&["--junctions"][..], &["--junctions", "follow"], &["--junctions", "shell", "--junctions", "skip"]] {
            let mut args = words(&["a", "--to", "d"]);
            args.extend(words(bad));
            assert!(parse(&args).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_can_stop_before_writing_or_leave_out_and_name_each_junction() {
        use std::fs;
        use rf_win::{fastcopy::Junctions, junction};

        // (the long form of the folder: the temporary folder can be given by its short name, RUNNER~1, and the line names the long one)
        let temp = std::env::temp_dir().canonicalize().unwrap();
        let temp = PathBuf::from(temp.to_string_lossy().trim_start_matches(r"\\?\"));
        let root = temp.join(format!("rf-copy-junctions-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let (src, shared, to) = (root.join("src"), root.join("shared"), root.join("out"));
        fs::create_dir_all(src.join("inner")).unwrap();
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("asset"), "original").unwrap();
        fs::write(src.join("inner/code"), "native").unwrap();
        fs::write(root.join("first"), "first").unwrap();
        let links = [(src.join("inner").join("vendor"), shared.clone()), (src.join("loop"), src.clone()), (root.join("broken"), root.join("gone"))];
        for (link, target) in &links {
            junction::point(link, target).unwrap();
        }
        let mut job = Job {
            items: vec![root.join("first"), src.clone(), root.join("broken")], to: to.clone(),
            exists: Resolve::KeepBoth, junctions: Some(Junctions::Fail),
        };
        assert!(copy(&job).unwrap_err().to_string().contains("junction"));
        assert!(!to.exists(), "even the first item must wait for the check of the last one");

        job.junctions = Some(Junctions::Skip);
        for _ in 0..2 {
            let line = copy(&job).unwrap();
            assert!(line.contains("Skipped junctions (3)"));
            for (link, target) in &links {
                assert!(line.contains(&link.display().to_string()), "missing {} in {line}", link.display());
                assert!(fs::symlink_metadata(to.join(link.strip_prefix(&root).unwrap())).is_err());
                assert_eq!(fs::read_link(link).unwrap(), *target);
            }
            assert_eq!(fs::read_to_string(to.join("src/inner/code")).unwrap(), "native");
        }

        job.junctions = Some(Junctions::Keep);
        assert!(copy(&job).is_err(), "keeping junctions needs a new or empty destination");
        job.to = root.join("fresh");
        copy(&job).unwrap();
        for (link, target) in &links {
            let new = job.to.join(link.strip_prefix(&root).unwrap());
            assert_eq!(fs::read_link(&new).unwrap(), *target, "even a link back into the source keeps its original target");
            assert_eq!(fs::read_link(link).unwrap(), *target);
            fs::remove_dir(new).unwrap();
            fs::remove_dir(link).unwrap();
        }
        assert_eq!(fs::read_to_string(shared.join("asset")).unwrap(), "original");
        assert_eq!(fs::read_to_string(src.join("inner/code")).unwrap(), "native");
        assert_eq!(fs::read_to_string(job.to.join("src/inner/code")).unwrap(), "native");
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn two_items_of_the_same_name_stop_a_copy_with_a_junction_rule_before_it_writes() {
        use rf_win::fastcopy::Junctions;
        let root = std::env::temp_dir().join(format!("rf-junction-names-{}", std::process::id()));
        let items = vec![root.join("left/data"), root.join("right/data")];
        for path in &items {
            std::fs::create_dir_all(path).unwrap();
        }
        for how in [Junctions::Skip, Junctions::Keep, Junctions::Fail] {
            let job = Job { items: items.clone(), to: root.join("out"), exists: Resolve::KeepBoth, junctions: Some(how) };
            assert!(copy(&job).unwrap_err().to_string().contains("same name"));
            assert!(!job.to.exists());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_with_a_junction_rule_never_writes_through_a_destination_link() {
        use std::fs;
        use rf_win::{fastcopy::Junctions, junction};

        let root = std::env::temp_dir().join(format!("rf-copy-junction-conflict-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let (src, shared, to) = (root.join("src"), root.join("shared"), root.join("out"));
        fs::create_dir_all(src.join("data")).unwrap();
        fs::create_dir_all(to.join("src")).unwrap();
        fs::create_dir(&shared).unwrap();
        fs::write(src.join("data/a"), "new").unwrap();
        fs::write(shared.join("a"), "old").unwrap();
        let link = to.join("src/data");
        junction::point(&link, &shared).unwrap();
        for rule in [Junctions::Skip, Junctions::Keep, Junctions::Fail] {
            for dest in [&to, &link.join("child")] {
                let job = Job { items: vec![src.clone()], to: dest.clone(), exists: Resolve::Replace, junctions: Some(rule) };
                assert!(copy(&job).is_err());
            }
        }
        assert_eq!(fs::read_link(&link).unwrap(), shared);
        assert_eq!(fs::read_to_string(shared.join("a")).unwrap(), "old");
        assert!(!shared.join("child").exists());
        fs::remove_dir(link).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_folder_is_copied_and_taken_names_are_treated_as_asked() {
        let root = std::env::temp_dir().join(format!("rf-copy-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (src, to) = (root.join("src"), root.join("new").join("to"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("sub").join("a.txt"), "one").unwrap();
        let landed = to.join("src").join("sub");
        let job = |exists| Job {
            items: vec![src.clone()], to: to.clone(), exists,
            #[cfg(windows)]
            junctions: None,
        };
        let read = || std::fs::read_to_string(landed.join("a.txt")).unwrap();

        copy(&job(Resolve::KeepBoth)).unwrap();
        assert_eq!(read(), "one", "the destination is made and the tree arrives");
        std::fs::write(src.join("sub").join("a.txt"), "two!").unwrap();
        assert!(copy(&job(Resolve::Skip)).unwrap().contains("1 already there"));
        assert_eq!(read(), "one", "skip leaves the file there");
        copy(&job(Resolve::KeepBoth)).unwrap();
        assert_eq!(read(), "one", "keep never touches the file there");
        assert_eq!(std::fs::read_dir(&landed).unwrap().count(), 2);
        copy(&job(Resolve::Replace)).unwrap();
        assert_eq!(read(), "two!");

        // an item that is in the folder already: only "keep" makes a second one
        for exists in [Resolve::Skip, Resolve::Replace] {
            copy(&Job { to: root.clone(), ..job(exists) }).unwrap();
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2, "src and new, no copy of src");

        let gone = Job { items: vec![src.clone(), root.join("nothing"), root.join("nor this")], to: root.join("never"), ..job(Resolve::KeepBoth) };
        let line = copy(&gone).unwrap_err().to_string();
        assert!(line.contains(&root.join("nothing").display().to_string()) && line.contains("nor this"), "every missing path is named: {line}");
        assert!(!root.join("never").exists(), "a missing item stops the copy before anything is written");
        let _ = std::fs::remove_dir_all(&root);
    }
}
