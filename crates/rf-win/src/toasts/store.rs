//! The notification list read from the database Windows keeps it in (`wpndatabase.db`), read-only.
//!
//! WHY NOT `GetNotificationsAsync`: on some machines (seen on build 26300, issue 824) Windows' notification service rewrites its
//! database for every notification each time that call lists them. Measured with 81 notifications: 5.7 s and about 775 MB written for
//! one call, so the bell's panel said "Loading" for 6 s at every opening. The same list read here takes milliseconds and writes nothing.
//!
//! The database is not documented. Anything unexpected in it (no file, another table layout, contents that are no XML, a read that breaks off) makes [`read`]
//! answer `None`, and the caller asks Windows as before. The user's choice for notification access is the caller's to check first.
//!
//! What a notification says is worked out as Windows' own call answers it (compared on build 26300): the `text` elements that stand
//! directly in the binding, without those of a group and without the attribution; `{name}` is filled in from the values the program
//! sent beside the text; a notification of the old templates (`ToastText02`) has its texts too.
//!
//! PRIVACY: the texts are the user's and are never logged.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use windows::ApplicationModel::AppInfo;
use windows::core::HSTRING;

use super::activate::{ReadOnlyDb, toast_xml};
use super::hint::notifications_dir;
use super::{Toast, now_unix, restext, toast_texts, unix_from_ticks};

/// The program a child id belongs to is the one that Windows names and that can be started (Phone Link has one id for each phone app).
/// (`s:listenerEnabled` in `HandlerSettings` hides nothing: Windows' call lists those senders too.)
const LIST: &str = "SELECT n.Id, n.ArrivalTime, n.Payload, COALESCE(NULLIF(h.ParentId, ''), h.PrimaryId) \
     FROM Notification n JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
     WHERE n.Type = 'toast' AND (COALESCE(n.ExpiryTime, 0) = 0 OR n.ExpiryTime > ?1) \
     ORDER BY n.ArrivalTime";

const VALUES: &str = "SELECT d.NotificationId, d.Key, d.Value FROM NotificationData d";

/// 1601-01-01 to 1970-01-01, in the 100 ns ticks the database has its times in.
const EPOCH_GAP_TICKS: i64 = 116_444_736_000_000_000;

struct Row {
    id: u32,
    arrived: i64,
    payload: Vec<u8>,
    app_id: String,
}

/// How long the shell may take to name a program. It is asked on the shell thread, which can be busy when the Dock starts.
const NAME_WAIT: Duration = Duration::from_millis(500);

/// The list as it is in Windows' database now, or `None` when it cannot be read there.
pub(super) fn read() -> Option<Vec<Toast>> {
    let (rows, values) = rows_now()?;
    let mut shell_answers = true;
    let toast = |r: Row| {
        let (title, body) = words(&r, &values)?;
        let app = name_of(&r.app_id, &mut shell_answers);
        Some(Toast { id: r.id, app_id: r.app_id, app, title, body, created: unix_from_ticks(r.arrived).max(0) })
    };
    Some(rows.into_iter().filter_map(toast).collect())
}

/// How many notifications [`read`] would list, without looking up their programs' names.
pub(super) fn count() -> Option<usize> {
    let (rows, values) = rows_now()?;
    Some(rows.iter().filter(|r| words(r, &values).is_some()).count())
}

fn rows_now() -> Option<(Vec<Row>, Values)> {
    let path = notifications_dir()?.join("wpndatabase.db");
    rows(&path, now_unix().saturating_mul(10_000_000).saturating_add(EPOCH_GAP_TICKS))
}

type Values = HashMap<(u32, String), String>;

fn rows(path: &Path, now_ticks: i64) -> Option<(Vec<Row>, Values)> {
    let db = ReadOnlyDb::open(path)?;
    let mut rows = Vec::new();
    db.each(LIST, Some(now_ticks), |r| {
        if let Ok(id) = u32::try_from(r.int(0)) {
            rows.push(Row { id, arrived: r.int(1), payload: r.bytes(2), app_id: r.text(3) });
        }
    })?;
    // (stored in a way this code does not know: that is not an empty list)
    if !rows.is_empty() && !rows.iter().any(|r| toast_xml(&r.payload).is_some_and(|x| roxmltree::Document::parse(x).is_ok())) {
        return None;
    }
    let mut values = Values::new();
    db.each(VALUES, None, |r| {
        if let Ok(id) = u32::try_from(r.int(0)) {
            values.insert((id, r.text(1)), r.text(2));
        }
    })?;
    Some((rows, values))
}

/// The title and the body, `None` when the notification says nothing.
fn words(row: &Row, values: &Values) -> Option<(String, String)> {
    let texts = binding_texts(&row.payload, |key| values.get(&(row.id, key.to_string())).cloned())?;
    let package = if texts.iter().any(|t| restext::is_reference(t)) { packaged(&row.app_id).1 } else { String::new() };
    toast_texts(texts.into_iter().filter_map(|t| restext::real(t, &package)))
}

/// A program's name for people: its package's, the one it registered for its notifications, or the Start menu's. A name that was found
/// is kept, because a list has a few programs with many notifications each. `shell_answers` turns false when the shell took too long,
/// so that one reading waits for it once at most.
fn name_of(app_id: &str, shell_answers: &mut bool) -> String {
    static KNOWN: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
    static UNKNOWN: Mutex<Option<HashMap<String, std::time::Instant>>> = Mutex::new(None);
    if let Ok(known) = KNOWN.lock()
        && let Some(hit) = known.as_ref().and_then(|m| m.get(app_id))
    {
        return hit.clone();
    }
    // an app with no name found was looked up again for every one of its toasts, every reading
    if let Ok(unknown) = UNKNOWN.lock()
        && unknown.as_ref().and_then(|m| m.get(app_id)).is_some_and(|t| t.elapsed() < Duration::from_secs(60))
    {
        return crate::sysstatus::media::app_name(app_id);
    }
    let (name, package) = packaged(app_id);
    let mut found = restext::real(name, &package).filter(|n| !n.trim().is_empty()).or_else(|| registered_name(app_id));
    if found.is_none() && *shell_answers {
        let id = app_id.to_string();
        let answer = crate::sta::call(NAME_WAIT, move || crate::dock::pins::packaged_name_here(&id));
        *shell_answers = answer.is_some();
        found = answer.flatten();
    }
    let Some(name) = found else {
        if let Ok(mut unknown) = UNKNOWN.lock() {
            let unknown = unknown.get_or_insert_with(HashMap::new);
            if unknown.len() >= 256 {
                unknown.clear();
            }
            unknown.insert(app_id.to_string(), std::time::Instant::now());
        }
        return crate::sysstatus::media::app_name(app_id);
    };
    if let Ok(mut known) = KNOWN.lock() {
        known.get_or_insert_with(HashMap::new).insert(app_id.to_string(), name.clone());
    }
    name
}

/// The name and the full name of the package behind a packaged app's id, both empty for another program.
fn packaged(app_id: &str) -> (String, String) {
    if !app_id.contains('!') {
        return Default::default();
    }
    keep_com();
    let Ok(info) = AppInfo::GetFromAppUserModelId(&HSTRING::from(app_id)) else { return Default::default() };
    let name = info.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string()).unwrap_or_default();
    let package = info.Package().and_then(|p| p.Id()).and_then(|id| id.FullName()).map(|s| s.to_string()).unwrap_or_default();
    (name, package)
}

/// The name a program without a package registered for its notifications (`DisplayName` under `AppUserModelId`). Windows' own parts
/// name a text in a DLL there (`@C:\Windows\system32\frameserver.dll,-202`).
fn registered_name(app_id: &str) -> Option<String> {
    if app_id.is_empty() || app_id.contains(['\\', '\0']) {
        return None;
    }
    let at = |root: &windows_registry::Key, prefix: &str| root.open(format!(r"{prefix}\{app_id}")).ok()?.get_string("DisplayName").ok();
    let name = at(windows_registry::CURRENT_USER, r"Software\Classes\AppUserModelId").or_else(|| at(windows_registry::LOCAL_MACHINE, r"SOFTWARE\Classes\AppUserModelId"))?;
    let name = if name.starts_with('@') { crate::pkgverbs::load_indirect_string(&name)? } else { restext::real(name, "")? };
    (!name.trim().is_empty()).then_some(name)
}

/// Keeps COM's multithreaded apartment up from here on. `AppInfo`'s factory is remembered for the whole process, but its DLL is unloaded
/// when the last thread of the apartment ends (a closed panel's reader can be that one), and the next use of it was an access violation.
fn keep_com() {
    static KEPT: std::sync::Once = std::sync::Once::new();
    KEPT.call_once(|| {
        // SAFETY: no arguments; the cookie is let go on purpose, the apartment stays until the process ends.
        let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
    });
}

/// The texts of a notification's binding, as `NotificationBinding.GetTextElements` lists them. `None` when it is no toast.
fn binding_texts(payload: &[u8], value: impl Fn(&str) -> Option<String>) -> Option<Vec<String>> {
    let doc = roxmltree::Document::parse(toast_xml(payload)?).ok()?;
    let visual = doc.root_element().children().find(|n| n.has_tag_name("visual"))?;
    let bindings = || visual.children().filter(|n| n.has_tag_name("binding"));
    let generic = bindings().find(|n| n.attribute("template").is_some_and(|t| t.eq_ignore_ascii_case("ToastGeneric")));
    let binding = generic.or_else(|| bindings().next())?;
    let texts = binding.children().filter(|n| n.has_tag_name("text") && !n.attribute("placement").is_some_and(|p| p.eq_ignore_ascii_case("attribution")));
    Some(
        texts
            .map(|n| {
                let text: String = n.children().filter_map(|c| c.text()).collect();
                let key = text.trim().strip_prefix('{').and_then(|t| t.strip_suffix('}'));
                key.and_then(&value).unwrap_or(text)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::super::activate::tests::TestDb;
    use super::{binding_texts, rows, words};

    fn texts(xml: &str) -> Option<Vec<String>> {
        binding_texts(xml.as_bytes(), |k| (k == "title").then(|| "bound value".to_string()))
    }

    /// The group, the value, the old template and the two languages: what Windows' own call gave for the same notifications on 26300.
    #[test]
    fn the_texts_are_those_windows_lists() {
        let generic = |inner: &str| format!(r#"<toast><visual><binding template="ToastGeneric">{inner}</binding></visual></toast>"#);
        let group = r#"<text>one</text><text>two &amp; more</text><group><subgroup><text>in group</text></subgroup></group><text placement="attribution">attr</text>"#;
        assert_eq!(texts(&generic(group)), Some(vec!["one".into(), "two & more".into()]));
        assert_eq!(texts(&generic("<text>{title}</text><text>plain</text>")), Some(vec!["bound value".into(), "plain".into()]));
        assert_eq!(texts(&generic("<text>{other}</text>")), Some(vec!["{other}".into()]), "a value the program did not send");
        assert_eq!(texts(&generic("")), Some(vec![]));
        let old = r#"<toast><visual><binding template="ToastText02"><text id="1">old</text><text id="2">line</text></binding></visual></toast>"#;
        assert_eq!(texts(old), Some(vec!["old".into(), "line".into()]));
        let two = r#"<toast><visual><binding template="ToastGeneric" lang="de-DE"><text>de</text></binding><binding template="ToastGeneric"><text>plain</text></binding></visual></toast>"#;
        assert_eq!(texts(two), Some(vec!["de".into()]));
        assert_eq!(texts("<tile/>"), None);
        assert_eq!(texts("<toast broken"), None);
    }

    const TABLES: &str = "CREATE TABLE NotificationHandler (RecordId INTEGER PRIMARY KEY, PrimaryId TEXT, ParentId TEXT);\
         CREATE TABLE NotificationData (NotificationId INTEGER, Key TEXT, Value TEXT);\
         CREATE TABLE Notification (Id INTEGER, HandlerId INTEGER, Type TEXT, Payload BLOB, ExpiryTime INT64, ArrivalTime INT64);";

    #[test]
    fn the_list_leaves_out_expired_notifications_and_tiles() {
        let xml = r#"CAST('<toast><visual><binding template="ToastGeneric"><text>{t}</text></binding></visual></toast>' AS BLOB)"#;
        let db = TestDb::new(
            "store-list",
            &format!(
                "{TABLES}\
                 INSERT INTO NotificationHandler VALUES (1, 'rf.test.desktop', NULL), (2, 'rf.test.child', 'rf.test.parent');\
                 INSERT INTO NotificationData VALUES (11, 't', 'hello');\
                 INSERT INTO Notification VALUES (11, 1, 'toast', {xml}, 0, 1000), (12, 2, 'toast', {xml}, 2000, 2000),\
                 (13, 1, 'toast', {xml}, 1000, 3), (14, 1, 'tile', {xml}, 0, 4);"
            ),
        );
        let (rows, values) = rows(db.path(), 1500).expect("the tables are all there");
        let list: Vec<_> = rows.iter().map(|r| (r.id, r.app_id.as_str(), r.arrived, words(r, &values).expect("it has a text").0)).collect();
        assert_eq!(list, [(11, "rf.test.desktop", 1000, "hello".to_string()), (12, "rf.test.parent", 2000, "{t}".to_string())]);
    }

    #[test]
    fn another_layout_or_no_file_is_no_answer() {
        let db = TestDb::new("store-layout", "CREATE TABLE Notification (Id INTEGER, Type TEXT, Payload BLOB);");
        assert!(rows(db.path(), 0).is_none(), "not an empty list: Windows is asked instead");
        assert!(rows(&db.path().with_extension("missing"), 0).is_none());
        let db = TestDb::new("store-format", &format!("{TABLES} INSERT INTO NotificationHandler VALUES (1, 'a', NULL); INSERT INTO Notification VALUES (1, 1, 'toast', X'0102', 0, 1);"));
        assert!(rows(db.path(), 0).is_none(), "contents that are no XML");
    }
}
