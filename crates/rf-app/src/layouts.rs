//! Per-folder layout memory (Settings → Layout → "Sync layout across folders" off): each
//! folder remembers its view, sort and grouping, like Files. Stored in
//! `%APPDATA%\rustyfiles\layouts.json`, written in the background after a change.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{OnceLock, mpsc};

use gpui::*;
use serde::{Deserialize, Serialize};

/// In memory a layout holds any sort key. On disk (`FolderLayoutFile`) the keys added later (tag,
/// path, sync) are written as `sort = "Name"` plus `sort_x = "tag"` etc., so that an OLDER build,
/// which has no such variants, still parses the whole file and sorts that folder by name; a
/// layout file written before `sort_x` existed has none and reads as before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "FolderLayoutFile", into = "FolderLayoutFile")]
pub struct FolderLayout {
    /// 0 details, 1 grid, 2 columns
    pub view: u8,
    pub sort: rf_core::SortKey,
    pub desc: bool,
    pub dirs_first: bool,
    #[serde(default)]
    pub files_first: bool,
    /// "Size" slider: Details row height / grid tile size (indices).
    #[serde(default = "default_row")]
    pub row_size: u8,
    #[serde(default = "default_grid")]
    pub grid_size: u8,
    /// 0 none, 1 name, 2 type, 3 modified, 4 size
    pub group: u8,
    /// The keys after `sort` when the list is sorted by several columns (Shift+click on headers).
    pub then: rf_core::SortThen,
    pub sort_property: Option<String>,
    pub group_property: Option<String>,
    /// The user turned grouping off in the Photos layout: entering Photos must not put the Month
    /// grouping back on (issue 3848). A file without it reads as false.
    pub photo_group_off: bool,
}

/// The shape in the file. `sort` is always a key every build knows; `sort_x` names a newer one.
#[derive(Serialize, Deserialize)]
struct FolderLayoutFile {
    view: u8,
    sort: rf_core::SortKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sort_x: Option<String>,
    desc: bool,
    dirs_first: bool,
    #[serde(default)]
    files_first: bool,
    #[serde(default = "default_row")]
    row_size: u8,
    #[serde(default = "default_grid")]
    grid_size: u8,
    group: u8,
    /// The keys after `sort` (Details sorted by several columns). An older build does not know
    /// the field and sorts by the first key alone; a file without it reads as no further keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    then: Vec<(rf_core::SortKey, rf_core::SortDir)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sort_property: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_property: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    photo_group_off: bool,
}

impl From<FolderLayout> for FolderLayoutFile {
    fn from(l: FolderLayout) -> Self {
        let (sort, sort_x) = l.sort.stored();
        FolderLayoutFile {
            view: l.view,
            sort,
            sort_x: sort_x.map(str::to_string),
            desc: l.desc,
            dirs_first: l.dirs_first,
            files_first: l.files_first,
            row_size: l.row_size,
            grid_size: l.grid_size,
            group: l.group,
            then: l.then.to_list(),
            sort_property: l.sort_property,
            group_property: l.group_property,
            photo_group_off: l.photo_group_off,
        }
    }
}

impl From<FolderLayoutFile> for FolderLayout {
    fn from(f: FolderLayoutFile) -> Self {
        let sort = rf_core::SortKey::from_stored(f.sort, f.sort_x.as_deref());
        FolderLayout {
            view: f.view,
            sort,
            then: rf_core::SortThen::from_list(sort, &f.then),
            desc: f.desc,
            dirs_first: f.dirs_first,
            files_first: f.files_first,
            row_size: f.row_size,
            grid_size: f.grid_size,
            group: f.group,
            sort_property: f.sort_property,
            group_property: f.group_property,
            photo_group_off: f.photo_group_off,
        }
    }
}

fn default_row() -> u8 {
    1
}
fn default_grid() -> u8 {
    2
}

#[derive(Default)]
struct Layouts {
    map: HashMap<String, FolderLayout>,
    loaded: bool,
    dirty_gen: u64,
}
impl Global for Layouts {}

const MAX: usize = 4000;

enum WriteJob {
    Layouts(std::path::PathBuf, HashMap<String, FolderLayout>),
    Columns(std::path::PathBuf, HashMap<String, crate::settings::ColumnPrefs>),
}

fn write_job(job: WriteJob) -> Result<(), String> {
    let (path, text) = match job {
        WriteJob::Layouts(path, map) => (path, serde_json::to_vec(&map)),
        WriteJob::Columns(path, map) => (path, serde_json::to_vec(&map)),
    };
    let text = text.map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_jobs(rx: mpsc::Receiver<WriteJob>) {
    for job in rx {
        if let Err(e) = write_job(job) {
            log::error!("layout: could not write: {e}");
        }
    }
}

fn write_later(job: WriteJob) {
    static WRITER: OnceLock<mpsc::Sender<WriteJob>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        if let Err(e) = std::thread::Builder::new().name("rf-layout-writer".into()).spawn(move || write_jobs(rx)) {
            log::error!("layout: could not start writer: {e}");
        }
        tx
    });
    if let Err(e) = writer.send(job) {
        log::error!("layout: could not queue write: {e}");
    }
}

fn file() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join("layouts.json"))
}

fn key(p: &Path) -> String {
    p.to_string_lossy().trim_end_matches('\\').to_lowercase()
}

fn store(cx: &mut App) -> &mut Layouts {
    if !cx.has_global::<Layouts>() {
        cx.set_global(Layouts::default());
    }
    let l = cx.global_mut::<Layouts>();
    if !l.loaded {
        l.loaded = true;
        if let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) {
            l.map = serde_json::from_str(&text).unwrap_or_default();
        }
    }
    l
}

pub fn get(path: &Path, cx: &mut App) -> Option<FolderLayout> {
    store(cx).map.get(&key(path)).cloned()
}

pub fn set(path: &Path, layout: FolderLayout, cx: &mut App) {
    let s = store(cx);
    if s.map.get(&key(path)) == Some(&layout) {
        return;
    }
    if s.map.len() >= MAX {
        // forget an arbitrary half; layouts are a convenience, not data
        let drop: Vec<String> = s.map.keys().take(MAX / 2).cloned().collect();
        for k in drop {
            s.map.remove(&k);
        }
    }
    s.map.insert(key(path), layout);
    write_soon(cx);
}

/// Puts the folder order of Settings into every remembered layout (issue 2949: the Folders
/// first switch changed nothing in a folder that had been shown before, because its remembered
/// layout still held the old order, and a restart read that back). A folder order chosen in a
/// folder after the switch was flipped is kept as before: it stands until the switch moves again.
pub fn set_order_everywhere(dirs_first: bool, files_first: bool, cx: &mut App) {
    if apply_order(&mut store(cx).map, dirs_first, files_first) {
        write_soon(cx);
    }
}

/// The order into every layout of `map`: true when one of them changed.
fn apply_order(map: &mut HashMap<String, FolderLayout>, dirs_first: bool, files_first: bool) -> bool {
    let mut changed = false;
    for l in map.values_mut() {
        if (l.dirs_first, l.files_first) != (dirs_first, files_first) {
            l.dirs_first = dirs_first;
            l.files_first = files_first;
            changed = true;
        }
    }
    changed
}

/// Writes the layouts in the background, a burst of changes once.
fn write_soon(cx: &mut App) {
    let s = store(cx);
    s.dirty_gen += 1;
    let gen_ = s.dirty_gen;
    // coalesce bursts (sort clicks) into one write
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
        let _ = cx.update(|cx| {
            let s = store(cx);
            if s.dirty_gen != gen_ {
                return;
            }
            if let Some(f) = file() {
                write_later(WriteJob::Layouts(f, s.map.clone()));
            } else {
                log::error!("layout: no configuration directory");
            }
        });
    })
    .detach();
}

// ------------------------------------------------------------------ a folder's own Details columns

/// The Details columns a folder was given in it (Settings › Layout › "Use the same layout and sorting in all folders" off; issue 755:
/// "it doesn't matter whether I turn it ON or OFF, the layout still applies to all folders": the columns were one set for every
/// folder). In a file of their own, `folder-columns.json`, so `layouts.json` stays as older builds read it. A folder without an entry
/// shows the columns of Settings.
#[derive(Default)]
struct FolderColumns {
    map: HashMap<String, crate::settings::ColumnPrefs>,
    loaded: bool,
    dirty_gen: u64,
}
impl Global for FolderColumns {}

fn columns_file() -> Option<std::path::PathBuf> {
    crate::settings::app_dir().map(|d| d.join("folder-columns.json"))
}

fn columns_store(cx: &mut App) -> &mut FolderColumns {
    if !cx.has_global::<FolderColumns>() {
        cx.set_global(FolderColumns::default());
    }
    let c = cx.global_mut::<FolderColumns>();
    if !c.loaded {
        c.loaded = true;
        if let Some(text) = columns_file().and_then(|f| std::fs::read_to_string(f).ok()) {
            c.map = serde_json::from_str(&text).unwrap_or_default();
        }
    }
    c
}

/// The columns `path` was given in it, if any.
pub fn columns(path: &Path, cx: &mut App) -> Option<crate::settings::ColumnPrefs> {
    columns_store(cx).map.get(&key(path)).cloned()
}

/// Keeps `cols` as `path`'s own columns (written in the background, a burst of changes once).
pub fn set_columns(path: &Path, cols: crate::settings::ColumnPrefs, cx: &mut App) {
    let s = columns_store(cx);
    if s.map.get(&key(path)) == Some(&cols) {
        return;
    }
    if s.map.len() >= MAX {
        let drop: Vec<String> = s.map.keys().take(MAX / 2).cloned().collect();
        for k in drop {
            s.map.remove(&k);
        }
    }
    s.map.insert(key(path), cols);
    s.dirty_gen += 1;
    let gen_ = s.dirty_gen;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(800)).await;
        let _ = cx.update(|cx| {
            let s = columns_store(cx);
            if s.dirty_gen != gen_ {
                return;
            }
            if let Some(f) = columns_file() {
                write_later(WriteJob::Columns(f, s.map.clone()));
            } else {
                log::error!("layout: no configuration directory");
            }
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rf_core::SortKey;
    use serde::Deserialize;

    // (not `use super::*`: that brings gpui's `test` attribute macro into scope and #[test] then loops)
    use super::{FolderLayout, WriteJob, apply_order, default_grid, default_row, write_job, write_jobs};

    fn layout(sort: SortKey) -> FolderLayout {
        FolderLayout { view: 0, sort, desc: true, dirs_first: true, files_first: false, row_size: 1, grid_size: 2, group: 0, then: rf_core::SortThen::NONE, sort_property: None, group_property: None, photo_group_off: false }
    }

    #[test]
    fn grouping_off_in_photos_survives_a_round_trip_and_old_files_read_as_on() {
        // issue 3848: the choice is in the file, and a file from before it has no such key
        let mut l = layout(SortKey::Name);
        l.photo_group_off = true;
        let text = serde_json::to_string(&l).unwrap();
        assert!(text.contains("photo_group_off"), "{text}");
        assert_eq!(serde_json::from_str::<FolderLayout>(&text).unwrap(), l);
        let old = r#"{"view":5,"sort":"Name","desc":true,"dirs_first":true,"group":0}"#;
        assert!(!serde_json::from_str::<FolderLayout>(old).unwrap().photo_group_off);
        let plain = serde_json::to_string(&layout(SortKey::Name)).unwrap();
        assert!(!plain.contains("photo_group_off"), "{plain}");
    }

    #[test]
    fn the_settings_order_reaches_every_remembered_layout() {
        let mut map = HashMap::from([("c:\\a".to_string(), layout(SortKey::Name)), ("c:\\b".to_string(), FolderLayout { dirs_first: false, files_first: true, ..layout(SortKey::Size) })]);
        assert!(apply_order(&mut map, false, false), "one layout held another order");
        assert!(map.values().all(|l| !l.dirs_first && !l.files_first), "both layouts took the mixed order");
        assert_eq!(map["c:\\b"].sort, SortKey::Size, "the rest of a layout is left as it was");
        assert!(!apply_order(&mut map, false, false), "the same order again changes nothing");
    }

    #[test]
    fn layout_writer_keeps_the_last_queued_snapshot() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("rustyfiles-layout-writer-{}-{stamp}", std::process::id()));
        let file = dir.join("layouts.json");
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || write_jobs(rx));
        for sort in [SortKey::Name, SortKey::Modified, SortKey::Size] {
            tx.send(WriteJob::Layouts(file.clone(), HashMap::from([("c:\\a".into(), layout(sort))]))).unwrap();
        }
        drop(tx);
        worker.join().unwrap();
        let saved: HashMap<String, FolderLayout> = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["c:\\a"].sort, SortKey::Size);
        assert!(write_job(WriteJob::Layouts(file.join("invalid.json"), HashMap::new())).is_err());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    /// What an older build's layout looked like: five sort keys, no `sort_x`, unknown fields ignored.
    #[derive(Deserialize, Debug, PartialEq)]
    enum OldKey {
        Name,
        Modified,
        Created,
        Size,
        Type,
    }
    #[derive(Deserialize, Debug)]
    #[allow(dead_code)]
    struct OldLayout {
        view: u8,
        sort: OldKey,
        desc: bool,
        dirs_first: bool,
        #[serde(default)]
        files_first: bool,
        #[serde(default = "default_row")]
        row_size: u8,
        #[serde(default = "default_grid")]
        grid_size: u8,
        group: u8,
    }

    #[test]
    fn a_layout_file_written_before_the_new_keys_still_loads() {
        let old = r#"{"c:\\a":{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":3},
                      "c:\\b":{"view":1,"sort":"Type","desc":false,"dirs_first":false,"files_first":true,"row_size":2,"grid_size":3,"group":0}}"#;
        let map: HashMap<String, FolderLayout> = serde_json::from_str(old).expect("old file parses");
        assert_eq!(map["c:\\a"].sort, SortKey::Size);
        assert_eq!(map["c:\\a"].row_size, 1, "fields missing in the old file take their defaults");
        assert!(map["c:\\b"].files_first);
        assert_eq!(map["c:\\b"].sort, SortKey::Type);
    }

    #[test]
    fn a_new_key_survives_a_round_trip() {
        for k in [SortKey::Tag, SortKey::Path, SortKey::Sync, SortKey::Modified] {
            let text = serde_json::to_string(&layout(k)).unwrap();
            let back: FolderLayout = serde_json::from_str(&text).unwrap();
            assert_eq!(back, layout(k), "{text}");
        }
    }

    #[test]
    fn a_new_key_is_written_as_name_so_that_an_older_build_reads_the_file() {
        let mut map = HashMap::new();
        map.insert("c:\\t".to_string(), layout(SortKey::Tag));
        map.insert("c:\\s".to_string(), layout(SortKey::Size));
        let text = serde_json::to_string(&map).unwrap();
        assert!(text.contains(r#""sort_x":"tag""#), "{text}");
        // an older build: every folder's layout reads, the new key's folder sorts by name
        let old: HashMap<String, OldLayout> = serde_json::from_str(&text).expect("an older build parses the file");
        assert_eq!(old["c:\\t"].sort, OldKey::Name);
        assert!(old["c:\\t"].desc);
        assert_eq!(old["c:\\s"].sort, OldKey::Size);
        // and the file of an older key carries no new field at all
        assert!(!serde_json::to_string(&layout(SortKey::Size)).unwrap().contains("sort_x"));
    }

    #[test]
    fn the_keys_after_the_first_are_kept_per_folder_and_an_old_file_has_none() {
        use rf_core::{SortDir, SortThen};
        let then = SortThen::from_list(SortKey::Name, &[(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        let with = FolderLayout { then, ..layout(SortKey::Name) };
        let text = serde_json::to_string(&with).unwrap();
        let back: FolderLayout = serde_json::from_str(&text).unwrap();
        assert_eq!(back.then.to_list(), vec![(SortKey::Size, SortDir::Desc), (SortKey::Type, SortDir::Asc)]);
        // an older build ignores the field and sorts by the first key alone
        let old: OldLayout = serde_json::from_str(&text).expect("an older build parses it");
        assert_eq!(old.sort, OldKey::Name);
        // no chain: nothing is written, and a file without the field reads as none
        assert!(!serde_json::to_string(&layout(SortKey::Size)).unwrap().contains("then"));
        let old_file = r#"{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":0}"#;
        assert!(serde_json::from_str::<FolderLayout>(old_file).unwrap().then.is_empty());
        // a key that cannot follow, or repeats the first, is dropped on reading
        let odd = r#"{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":0,"then":[["Size","Asc"],["Tag","Asc"],["Name","Desc"]]}"#;
        assert_eq!(serde_json::from_str::<FolderLayout>(odd).unwrap().then.to_list(), vec![(SortKey::Name, SortDir::Desc)]);
    }

    #[test]
    fn a_key_name_from_a_later_build_leaves_the_key_an_older_build_would_read() {
        let text = r#"{"view":0,"sort":"Modified","sort_x":"owner","desc":false,"dirs_first":true,"group":0}"#;
        let l: FolderLayout = serde_json::from_str(text).unwrap();
        assert_eq!(l.sort, SortKey::Modified);
    }

    #[test]
    fn property_sort_and_group_survive_a_round_trip_and_old_readers() {
        let mut l = layout(SortKey::Modified);
        l.sort_property = Some("System.Photo.DateTaken".into());
        l.group_property = Some("System.Music.AlbumTitle".into());
        let text = serde_json::to_string(&l).unwrap();
        assert_eq!(serde_json::from_str::<FolderLayout>(&text).unwrap(), l);
        let old: OldLayout = serde_json::from_str(&text).unwrap();
        assert_eq!(old.sort, OldKey::Modified);
        let old_file = r#"{"view":0,"sort":"Size","desc":true,"dirs_first":true,"group":0}"#;
        let old: FolderLayout = serde_json::from_str(old_file).unwrap();
        assert_eq!(old.sort_property, None);
        assert_eq!(old.group_property, None);
    }
}
