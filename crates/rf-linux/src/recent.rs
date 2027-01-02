//! The desktop's recent items on Linux: `recently-used.xbel` in the data folder, which GTK's and KDE's programs (and
//! the file chooser) write when a file is opened. Read for Home's "Recent", the way Windows' Recent folder is.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// The folder that holds `recently-used.xbel` (`$XDG_DATA_HOME`, else `~/.local/share`): watched for changes.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
}

/// The recent local items, newest first, each once: (path, when it was last used in ms since 1970).
pub fn items(limit: usize) -> Vec<(PathBuf, i64)> {
    let Some(file) = dir().map(|d| d.join("recently-used.xbel")) else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let mut out = parse(&text);
    out.sort_by(|a, b| b.1.cmp(&a.1));
    // Newest first, so the first sight of a path is its newest use. Stop at
    // the limit instead of deduping the whole file and throwing the rest away.
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut kept = Vec::with_capacity(limit.min(out.len()));
    for item in out {
        if kept.len() >= limit {
            break;
        }
        if seen.insert(item.0.clone()) {
            kept.push(item);
        }
    }
    kept
}

/// Every `<bookmark>` of an xbel file that names a local file: its path and the latest of its `modified` and `visited`
/// times. Pure; a bookmark it cannot read is left out.
pub(crate) fn parse(text: &str) -> Vec<(PathBuf, i64)> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("<bookmark ") {
        rest = &rest[at + "<bookmark ".len()..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..end];
        let Some(path) = attr(tag, "href").and_then(|h| file_uri_path(&unescape(h))) else { continue };
        let used = ["modified", "visited", "added"].iter().filter_map(|k| attr(tag, k).and_then(parse_time)).max();
        if let Some(ms) = used {
            out.push((path, ms));
        }
    }
    out
}

/// The value of `name="..."` in a tag's attributes.
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = tag[from..].find(name) {
        let start = from + i;
        let before_ok = start == 0 || tag[..start].ends_with(char::is_whitespace);
        let after = &tag[start + name.len()..];
        if before_ok && let Some(v) = after.strip_prefix("=\"") {
            return v.find('"').map(|e| &v[..e]);
        }
        from = start + name.len();
    }
    None
}

/// The five XML entities and numeric references.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let name = &tail[1..semi];
        let ch = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n if n.starts_with("#x") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32),
            n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=semi]),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// The path of a `file://` URI on this computer (`file:///a%20b`, `file://localhost/a`); other places (sftp, smb, a
/// trash or a recent: URI) have none.
pub(crate) fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            raw.push(b);
            i += 3;
            continue;
        }
        raw.push(bytes[i]);
        i += 1;
    }
    use std::os::unix::ffi::OsStringExt as _;
    let path = PathBuf::from(std::ffi::OsString::from_vec(raw));
    Path::new(&path).is_absolute().then_some(path)
}

/// An RFC 3339 time in UTC as xbel writes it ("2025-10-08T12:38:09.638324Z"), in ms since 1970.
fn parse_time(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, ""));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let ms: i64 = format!("{:0<3}", frac.chars().take(3).collect::<String>()).parse().ok()?;
    Some(((days_from_civil(y, m, day) * 24 + hh) * 60 + mm) * 60_000 + ss * 1000 + ms)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Records a file opened from here in `recently-used.xbel`, so Home's "Recent" has it and so do the other programs' recent lists
/// (nothing else wrote it: only GTK's and KDE's programs do, so a file opened from rustyfiles was never there). A folder or an
/// address is not recorded. Best effort: a list that cannot be read or written is left alone.
pub fn note(path: &Path) {
    if !path.is_absolute() || !path.is_file() {
        return;
    }
    let Some(dir) = dir() else { return };
    let mime = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(crate::openwith::mime_for_ext)
        .unwrap_or_else(|| "application/octet-stream".to_string());
    if let Err(e) = note_in(&dir, path, &mime, chrono::Utc::now()) {
        log::warn!("recent files: {e}");
    }
}

fn note_in(dir: &Path, path: &Path, mime: &str, now: chrono::DateTime<chrono::Utc>) -> std::io::Result<()> {
    let mut file = dir.join("recently-used.xbel");
    // (a list kept in a dotfiles repository is a link: the file it points to is written, the link stays)
    if let Ok(real) = std::fs::canonicalize(&file) {
        file = real;
    }
    // (one at a time: several files opened at once would each write the list they read, and all but the last be lost)
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let old = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        // (a list that cannot be read is not replaced by one with a single item)
        Err(e) => return Err(e),
    };
    let stamp = now.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let Some(text) = with_recorded(&old, path, mime, &stamp) else { return Ok(()) };
    std::fs::create_dir_all(dir)?;
    let scratch = file.with_file_name(format!("recently-used.xbel.rf-{}", std::process::id()));
    // (readable by its owner only, as GTK writes it: the list says what was opened)
    let written = {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let _ = std::fs::remove_file(&scratch);
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&scratch).and_then(|mut f| f.write_all(text.as_bytes()))
    };
    if let Err(e) = written.and_then(|()| std::fs::rename(&scratch, &file)) {
        let _ = std::fs::remove_file(&scratch);
        return Err(e);
    }
    Ok(())
}

const XBEL_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xbel version=\"1.0\"\n      xmlns:bookmark=\"http://www.freedesktop.org/standards/desktop-bookmarks\"\n      xmlns:mime=\"http://www.freedesktop.org/standards/shared-mime-info\"\n>\n";

/// `text` (a `recently-used.xbel`, empty for none yet) with `path` used at `stamp`: the times of its bookmark when it has one
/// (however its address is written), else a new bookmark at the end. `None` for a file that is not an xbel list this can add to
/// (it is left as it is).
fn with_recorded(text: &str, path: &Path, mime: &str, stamp: &str) -> Option<String> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    let entry = format!(
        "  <bookmark href=\"{uri}\" added=\"{stamp}\" modified=\"{stamp}\" visited=\"{stamp}\">\n    <info>\n      <metadata owner=\"http://freedesktop.org\">\n        <mime:mime-type type=\"{}\"/>\n        <bookmark:applications>\n          <bookmark:application name=\"rustyfiles\" exec=\"&apos;rustyfiles %u&apos;\" modified=\"{stamp}\" count=\"1\"/>\n        </bookmark:applications>\n      </metadata>\n    </info>\n  </bookmark>\n",
        mime.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
    );
    if text.trim().is_empty() {
        return Some(format!("{XBEL_HEAD}{entry}</xbel>\n"));
    }
    // (the new bookmark's prefixes must be declared by the file)
    if !text.contains("xmlns:bookmark") || !text.contains("xmlns:mime") {
        return None;
    }
    let close = text.rfind("</xbel>")?;
    let mut from = 0;
    while let Some(at) = text[from..].find("<bookmark ") {
        let start = from + at + "<bookmark ".len();
        let Some(len) = text[start..].find('>') else { break };
        let tag = &text[start..start + len];
        if attr(tag, "href").and_then(|h| file_uri_path(&unescape(h))).is_some_and(|p| p == path) {
            let tag = set_attr(&set_attr(tag, "modified", stamp), "visited", stamp);
            return Some(format!("{}{}{}", &text[..start], tag, &text[start + len..]));
        }
        from = start + len;
    }
    Some(format!("{}{}{}", &text[..close], entry, &text[close..]))
}

/// `tag` with `name="value"`: the attribute's value replaced, or the attribute added at the end.
fn set_attr(tag: &str, name: &str, value: &str) -> String {
    match attr(tag, name) {
        Some(old) => {
            let start = old.as_ptr() as usize - tag.as_ptr() as usize;
            format!("{}{}{}", &tag[..start], value, &tag[start + old.len()..])
        }
        None => format!("{tag} {name}=\"{value}\""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_bookmarks_are_read_with_their_latest_time() {
        let text = r#"<?xml version="1.0"?>
<xbel version="1.0">
  <bookmark href="file:///home/u/Documents" added="2025-10-08T12:26:42.635183Z" modified="2025-10-08T12:38:09.638324Z" visited="2025-10-08T12:26:42.635184Z">
  </bookmark>
  <bookmark href="file:///home/u/a%20b%26c/%D1%84.txt" added="1970-01-01T00:00:01Z" modified="1970-01-01T00:00:02.5Z" visited="1970-01-01T00:00:00Z"/>
  <bookmark href="sftp://host/x.txt" added="2025-01-01T00:00:00Z" modified="2025-01-01T00:00:00Z" visited="2025-01-01T00:00:00Z"/>
  <bookmark href="file:///home/u/it&apos;s&amp;more.txt" modified="2000-02-29T23:59:59Z"/>
</xbel>"#;
        let items = parse(text);
        assert_eq!(items.len(), 3, "the sftp one is not a local file");
        assert_eq!(items[0], (PathBuf::from("/home/u/Documents"), 1_759_927_089_638));
        assert_eq!(items[1], (PathBuf::from("/home/u/a b&c/ф.txt"), 2_500));
        assert_eq!(items[2], (PathBuf::from("/home/u/it's&more.txt"), 951_868_799_000));
    }

    #[test]
    fn odd_uris_and_times_are_left_out() {
        assert_eq!(file_uri_path("file://localhost/tmp/x"), Some(PathBuf::from("/tmp/x")));
        assert_eq!(file_uri_path("file://otherhost/tmp/x"), None);
        assert_eq!(file_uri_path("trash:///x"), None);
        assert_eq!(file_uri_path("file:///bad%2"), Some(PathBuf::from("/bad%2")));
        assert_eq!(parse_time("2025-13-01T00:00:00Z"), None);
        assert_eq!(parse_time("2025-01-01T00:00:00+02:00"), None);
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert!(parse(r#"<bookmark href="file:///a" />"#).is_empty(), "no time: not listed");
    }

    #[test]
    fn an_opened_file_is_added_once_and_the_list_keeps_what_it_had() {
        let when = "2026-12-27T01:00:00.000000Z";
        let old = "<?xml version=\"1.0\"?>\n<xbel version=\"1.0\" xmlns:bookmark=\"b\" xmlns:mime=\"m\">\n  <bookmark href=\"file:///home/u/old.txt\" added=\"2025-01-01T00:00:00Z\" modified=\"2025-01-01T00:00:00Z\" visited=\"2025-01-01T00:00:00Z\">\n  </bookmark>\n</xbel>\n";
        let new = with_recorded(old, Path::new("/home/u/a b&c.txt"), "text/plain", when).unwrap();
        assert!(new.starts_with(&old[..old.len() - "</xbel>\n".len()]), "what was there is kept as it was");
        assert!(new.contains("href=\"file:///home/u/a%20b%26c.txt\""));
        assert!(new.contains("<mime:mime-type type=\"text/plain\"/>"));
        let items = parse(&new);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1], (PathBuf::from("/home/u/a b&c.txt"), 1_798_333_200_000));
        // (opened again later: its times are renewed, no second bookmark)
        let later = with_recorded(&new, Path::new("/home/u/a b&c.txt"), "text/plain", "2026-12-27T02:00:00.000000Z").unwrap();
        assert_eq!(parse(&later).len(), 2);
        assert_eq!(parse(&later)[1].1, 1_798_336_800_000);
    }

    #[test]
    fn a_bookmark_written_another_way_is_found_and_renewed() {
        // (GTK leaves characters such as "," and "@" as they are; the file is the same one)
        let old = "<xbel version=\"1.0\" xmlns:bookmark=\"b\" xmlns:mime=\"m\">\n  <bookmark href=\"file:///home/u/a,b@c.txt\" added=\"2025-01-01T00:00:00Z\" modified=\"2025-01-01T00:00:00Z\" visited=\"2025-01-01T00:00:00Z\">\n    <info/>\n  </bookmark>\n</xbel>\n";
        let new = with_recorded(old, Path::new("/home/u/a,b@c.txt"), "text/plain", "2026-12-27T01:00:00.000000Z").unwrap();
        assert_eq!(new.matches("<bookmark ").count(), 1);
        assert!(new.contains("href=\"file:///home/u/a,b@c.txt\" added=\"2025-01-01T00:00:00Z\" modified=\"2026-12-27T01:00:00.000000Z\" visited=\"2026-12-27T01:00:00.000000Z\""));
        assert!(new.contains("<info/>"));
    }

    #[test]
    fn a_list_that_is_none_is_made_and_one_that_is_not_an_xbel_list_is_left_alone() {
        let made = with_recorded("", Path::new("/tmp/x.png"), "image/png", "2026-12-27T01:00:00.000000Z").unwrap();
        assert!(made.starts_with("<?xml") && made.ends_with("</xbel>\n"));
        assert_eq!(parse(&made).len(), 1);
        assert_eq!(with_recorded("not xml at all", Path::new("/tmp/x.png"), "image/png", "t"), None);
        assert_eq!(with_recorded("<xbel version=\"1.0\"></xbel>", Path::new("/tmp/x.png"), "image/png", "t"), None, "no prefixes declared");
    }

    #[test]
    fn noting_a_file_writes_the_list_in_the_data_folder() {
        let dir = std::env::temp_dir().join(format!("rf-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("some file.txt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, "x").unwrap();
        let data = dir.join("data");
        let now = chrono::DateTime::from_timestamp(1_798_333_200, 0).unwrap();
        note_in(&data, &file, "text/plain", now).unwrap();
        note_in(&data, &file, "text/plain", now + chrono::Duration::hours(1)).unwrap();
        let text = std::fs::read_to_string(data.join("recently-used.xbel")).unwrap();
        assert_eq!(parse(&text), [(file.clone(), 1_798_336_800_000)]);
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::metadata(data.join("recently-used.xbel")).unwrap().permissions().mode() & 0o777, 0o600, "its owner's only");
        assert!(std::fs::read_dir(&data).unwrap().all(|e| e.unwrap().file_name() == "recently-used.xbel"), "no scratch file is left");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
