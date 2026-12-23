//! Changes within one listed folder. Keep the displayed type with each name:
//! a file replaced by a directory must never turn Delete into a purge.
use super::*;

pub(crate) enum Edit {
    Create { base: String, dir: bool },
    Rename { old: String, new: String, dir: bool },
    Delete(Vec<(String, bool)>),
}

enum Method {
    Mkdir,
    DeleteFile,
    Purge,
}

// Only a single child can be the target, even at the root of an account.
pub(in crate::hyperdrive) struct Change {
    method: Method,
    item: CloudPath,
}

impl Change {
    fn child(parent: &CloudPath, name: &str, method: Method) -> Result<Self> {
        Ok(Self { method, item: parent.child(name).ok_or_else(unsafe_path)? })
    }

    pub(in crate::hyperdrive) fn parts(&self) -> (&'static str, Value, u64) {
        let method = match self.method {
            Method::Mkdir => "operations/mkdir",
            Method::DeleteFile => "operations/deletefile",
            Method::Purge => "operations/purge",
        };
        (method, json!({"fs": format!("{}:", self.item.remote()), "remote": self.item.path(), "_async": true}), MAX_REPLY)
    }
}

struct EmptyFile(PathBuf);

pub(super) fn random_id() -> Option<u128> {
    let bytes = rf_win::helper::secret()?;
    Some(u128::from_le_bytes(bytes[..16].try_into().ok()?))
}

impl EmptyFile {
    fn create() -> Result<Self> {
        let failed = || anyhow!(t!("Boş dosya oluşturulamadı."));
        let dir = crate::hyperdrive::data_dir().ok_or_else(failed)?;
        let id = random_id().ok_or_else(failed)?;
        let path = std::path::absolute(dir).map_err(|_| failed())?.join(format!("new-{id:x}.tmp"));
        std::fs::File::create_new(&path).map_err(|_| failed())?;
        Ok(Self(path))
    }
}

impl Drop for EmptyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn new_name(names: &HashMap<String, String>, base: &str, dir: bool) -> String {
    let ext = if dir { "" } else { ".txt" };
    let mut name = format!("{base}{ext}");
    let mut n = 2;
    while names.contains_key(&name.to_uppercase()) {
        name = format!("{base} ({n}){ext}");
        n += 1;
    }
    name
}

fn case_only(old: &str, new: &str) -> bool {
    old != new && old.to_uppercase() == new.to_uppercase()
}

fn temporary_name(id: u128) -> String {
    // Leave room even when the original name is at the provider's length limit.
    format!("rf-rename-{id:032x}")
}

fn rename_steps(old: &str, new: &str, temp: Option<&str>, mut move_one: impl FnMut(&str, &str) -> Result<bool>) -> Result<bool> {
    let Some(temp) = temp else { return move_one(old, new) };
    let incomplete = || format!("{} {temp}", t!("Yeniden adlandırma tamamlanamadı. Geçici adı kontrol edin."));
    match move_one(old, temp) {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(e) => bail!("{} {e}", incomplete()),
    }
    // Don't roll back a partial folder move. The user needs the intermediate
    // name even if the second move was stopped before it was submitted.
    match move_one(temp, new) {
        Ok(true) => Ok(true),
        Ok(false) => bail!("{}", incomplete()),
        Err(e) => bail!("{} {e}", incomplete()),
    }
}

fn check_source(names: &HashMap<String, String>, name: &str, dir: bool, info: Option<Info>) -> Result<()> {
    // A provider may allow two items with exactly the same name. RC can only address one by path.
    ensure!(names.get(&name.to_uppercase()).is_some_and(|s| s == name)
        && info.is_some_and(|i| i.dir == dir), "{}", t!("Öğe değişmiş veya adı birden fazla öğede kullanılıyor. Klasörü yenileyin."));
    Ok(())
}

fn check_free(names: &HashMap<String, String>, name: &str, info: Option<Info>) -> Result<()> {
    ensure!(!names.contains_key(&name.to_uppercase()) && info.is_none(), "{}", t!("Bu adda bir öğe zaten var. Başka bir ad deneyin."));
    Ok(())
}

impl Session {
    fn change(&self, folder: &CloudPath, tracker: &Tracker, request: Request<'_>) -> Result<bool> {
        MANAGER.lock().authorize(self.client.generation, folder).map_err(message)?;
        self.submit(request, tracker, |stats| {
            let (done, total) = progress(0, stats, Some(0)).unwrap_or_default();
            tracker.bytes.set(done, total);
        })
    }
}

fn delete_items(
    folder: &CloudPath, items: Vec<(String, bool)>, names: &HashMap<String, String>, tracker: &Tracker,
    mut inspect: impl FnMut(&Endpoint) -> Result<Option<Info>>,
    mut submit: impl FnMut(&Change, u32, u32) -> Result<bool>,
) -> Result<bool> {
    let count = items.len() as u32;
    for (i, (name, dir)) in items.into_iter().enumerate() {
        if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
        let change = Change::child(folder, &name, if dir { Method::Purge } else { Method::DeleteFile })?;
        let item = Endpoint::Cloud(change.item.clone());
        (tracker.on_progress)(count, i as u32, Some(name.clone()));
        let _guard = Active::reserve(&item, &item, true)?;
        check_source(names, &name, dir, inspect(&item)?)?;
        if tracker.cancel.load(Ordering::Relaxed) || !submit(&change, count, i as u32)? { return Ok(false); }
        (tracker.on_progress)(count, i as u32 + 1, None);
    }
    Ok(true)
}

fn deleted(stats: &Value) -> u64 {
    stats["deletes"].as_u64().unwrap_or(0).saturating_add(stats["deletedDirs"].as_u64().unwrap_or(0))
}

pub(crate) fn run(
    generation: u64, folder: CloudPath, edit: Edit, tracker: &Tracker, selected: &mut Option<String>,
) -> Result<bool> {
    if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
    let parent = Endpoint::Cloud(folder.clone());
    let session = Session::open(generation, &[], &parent)?;
    let names = session.names(&parent)?;
    match edit {
        Edit::Create { base, dir } => {
            let name = new_name(&names, &base, dir);
            let dst = parent.child(&name)?;
            (tracker.on_progress)(1, 0, Some(name.clone()));
            let _guard = Active::reserve(&dst, &dst, true)?;
            check_free(&names, &name, session.inspect(&dst)?)?;
            let done = if dir {
                session.change(&folder, tracker, Request::Change(&Change::child(&folder, &name, Method::Mkdir)?))?
            } else {
                let tmp = EmptyFile::create()?;
                let job = Job { src: Endpoint::parse(&tmp.0)?, dst, kind: Transfer::Copy, dir, size: Some(0), replace: false };
                session.change(&folder, tracker, Request::Submit(&job))?
            };
            if !done { return Ok(false); }
            *selected = Some(name);
        }
        Edit::Rename { old, new, dir } => {
            let src = parent.child(&old)?;
            let dst = parent.child(&new)?;
            (tracker.on_progress)(1, 0, Some(old.clone()));
            let temp = if case_only(&old, &new) {
                Some(temporary_name(random_id().ok_or_else(|| anyhow!(t!("Yeniden adlandırılamadı")))?))
            } else { None };
            // Reservations fold case, so the original also reserves the final spelling.
            let first = match &temp { Some(n) => parent.child(n)?, None => dst };
            let _guard = Active::reserve(&src, &first, true)?;
            let mut current_names = names;
            let done = rename_steps(&old, &new, temp.as_deref(), |from, to| {
                if tracker.cancel.load(Ordering::Relaxed) { return Ok(false); }
                if from != old.as_str() {
                    current_names = session.names(&parent)?;
                    tracker.bytes.set(0, 0);
                    (tracker.on_progress)(1, 0, Some(from.to_owned()));
                }
                let src = parent.child(from)?;
                let dst = parent.child(to)?;
                if dir {
                    let path = folder.child(from).ok_or_else(unsafe_path)?;
                    tree_size(&session.call(Request::Tree(&path)).map_err(message)?, false)?;
                }
                check_source(&current_names, from, dir, session.inspect(&src)?)?;
                check_free(&current_names, to, session.inspect(&dst)?)?;
                let job = Job { src, dst, kind: Transfer::Move, dir, size: None, replace: false };
                if !session.change(&folder, tracker, Request::Submit(&job))? { return Ok(false); }
                // A backend can move the contents and leave the old root.
                // Never purge it: a new child may already have appeared there.
                if dir {
                    ensure!(session.inspect(&job.src).map_err(|_| lost())?.is_none(),
                        "{}", t!("Klasörün adı tam olarak değiştirilemedi. Eski klasör hâlâ var."));
                    if !session.inspect(&job.dst).map_err(|_| lost())?.is_some_and(|i| i.dir) { return Err(lost()); }
                }
                Ok(true)
            })?;
            if !done { return Ok(false); }
            *selected = Some(new);
        }
        Edit::Delete(items) => {
            return delete_items(&folder, items, &names, tracker, |item| session.inspect(item), |change, count, i| {
                MANAGER.lock().authorize(generation, &folder).map_err(message)?;
                session.submit(Request::Change(change), tracker, |stats| {
                    // A purge has no byte total. Show the running count inside this folder separately.
                    let n = deleted(stats);
                    if n > 0 {
                        let label = format!("{} — {} {n}", change.item.name(), t!("Silinen öğe sayısı"));
                        (tracker.on_progress)(count, i, Some(label));
                    }
                })
            });
        }
    }
    (tracker.on_progress)(1, 1, None);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(dir: bool) -> Option<Info> {
        Some(Info { dir, size: None, time: None })
    }

    #[test]
    fn changes_only_address_one_child_and_never_purge_a_root() {
        let root = CloudPath::root("Work").unwrap();
        for bad in ["", ".", "..", "/a", "b/..", "a\\b", "x\ny"] {
            assert!(Change::child(&root, bad, Method::Purge).is_err());
        }
        let folder = root.child("İzmir").unwrap();
        for (verb, method) in [(Method::Mkdir, "operations/mkdir"), (Method::Purge, "operations/purge"),
            (Method::DeleteFile, "operations/deletefile")] {
            let change = Change::child(&folder, "May", verb).unwrap();
            let (call, args, _) = Request::Change(&change).parts();
            assert_eq!(call, method);
            assert_eq!(args, json!({"fs":"Work:", "remote":"İzmir/May", "_async":true}));
        }
    }

    #[test]
    fn only_a_spelling_change_uses_a_temporary_sibling() {
        assert!(case_only("photo.jpg", "Photo.jpg"));
        assert!(case_only("ışık", "IŞIK"));
        assert!(!case_only("a", "a"));
        assert!(!case_only("a", "b"));
        let temp = temporary_name(1);
        assert!(valid_leaf(&temp));
        assert_eq!(temp, "rf-rename-00000000000000000000000000000001");
        assert_ne!(temp, temporary_name(2));
        let mut calls = Vec::new();
        assert!(rename_steps("photo.jpg", "Photo.jpg", Some(&temp), |from, to| {
            calls.push((from.to_owned(), to.to_owned()));
            Ok(true)
        }).unwrap());
        assert_eq!(calls, [("photo.jpg".into(), temp.clone()), (temp, "Photo.jpg".into())]);
    }

    #[test]
    fn a_failed_or_cancelled_second_move_gives_the_temporary_name() {
        let temp = temporary_name(27);
        for cancelled in [false, true] {
            let mut calls = 0;
            let result = rename_steps("may", "May", Some(&temp), |_, _| {
                calls += 1;
                if calls == 1 { Ok(true) } else if cancelled { Ok(false) } else { Err(lost()) }
            });
            assert_eq!(calls, 2);
            assert!(result.unwrap_err().to_string().contains(&temp));
        }
    }

    #[test]
    fn new_names_and_renames_need_both_a_free_listing_and_a_missing_stat() {
        let names = HashMap::from([
            ("NEW.TXT".into(), "new.txt".into()), ("NEW (2).TXT".into(), "New (2).txt".into()),
            ("NEW".into(), "new".into()), ("AMBIGUOUS".into(), String::new()),
        ]);
        assert_eq!(new_name(&names, "New", false), "New (3).txt");
        assert_eq!(new_name(&names, "New", true), "New (2)");
        assert!(check_free(&names, "New", None).is_err());
        assert!(check_free(&names, "Free", info(false)).is_err());
        assert!(check_free(&names, "Free", info(true)).is_err());
        assert!(check_free(&names, "Free", None).is_ok());
        assert!(check_source(&names, "ambiguous", true, info(true)).is_err());
        assert!(check_source(&names, "new", false, None).is_err());
        assert!(check_source(&names, "new", false, info(true)).is_err());
    }

    #[test]
    fn a_changed_type_stops_deletion_before_submission() {
        let parent = CloudPath::root("changed").unwrap();
        let names = HashMap::from([("FILE".into(), "file".into())]);
        let tracker = Tracker::new(Box::new(|_, _, _| {}), Arc::default());
        let result = delete_items(&parent, vec![("file".into(), false)], &names, &tracker,
            |_| Ok(info(true)), |_, _, _| panic!("must not purge a replacement directory"));
        assert!(result.is_err());
    }

    #[test]
    fn cancel_during_a_purge_leaves_later_items_alone() {
        let parent = CloudPath::root("batch").unwrap();
        let names = HashMap::from([("A".into(), "a".into()), ("B".into(), "b".into()), ("C".into(), "c".into())]);
        let items = vec![("a".into(), false), ("b".into(), true), ("c".into(), false)];
        let tracker = Tracker::new(Box::new(|_, _, _| {}), Arc::default());
        let mut calls = Vec::new();
        let result = delete_items(&parent, items, &names, &tracker,
            |item| Ok(info(item.name()? == "b")), |change, count, i| {
                assert_eq!(count, 3);
                assert_eq!(i as usize, calls.len());
                calls.push(change.parts().0);
                Ok(i == 0)
            });
        assert!(!result.unwrap());
        assert_eq!(calls, ["operations/deletefile", "operations/purge"]);
        assert_eq!(deleted(&json!({"deletes": 7, "deletedDirs": 2, "bytes": 500})), 9);
        assert_eq!(deleted(&json!({})), 0);
        assert_eq!(deleted(&json!({"deletes":u64::MAX, "deletedDirs":1})), u64::MAX);
    }
}
