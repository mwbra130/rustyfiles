//! FTP browsing and transfers through WinINet (built into Windows: no extra dependency, uses
//! the system proxy settings). Locations are `ftp://[user[:pass]@]host[:port]/path` strings;
//! inside the app they travel as `PathBuf`s, so backslashes that `Path::join` adds are
//! normalized here. Blocking: call off the UI thread.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rf_core::Entry;
use windows::Win32::Networking::WinInet::{
    FTP_TRANSFER_TYPE_BINARY, FtpCreateDirectoryW, FtpDeleteFileW, FtpFindFirstFileW, FtpGetFileW, FtpPutFileW, FtpRemoveDirectoryW,
    FtpRenameFileW, FtpSetCurrentDirectoryW, INTERNET_DEFAULT_FTP_PORT,
    INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_PASSIVE, INTERNET_FLAG_RELOAD, INTERNET_OPEN_TYPE_PRECONFIG,
    INTERNET_SERVICE_FTP, InternetCloseHandle, InternetConnectW, InternetFindNextFileW, InternetGetLastResponseInfoA, InternetOpenW,
};
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::core::{PCWSTR, PSTR};

use crate::wide::wide;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtpUrl {
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub pass: Option<String>,
    /// Always starts with '/', no trailing '/' except for the root.
    pub path: String,
}

pub fn is_ftp(p: &Path) -> bool {
    // byte-safe: never slice inside a multi-byte character (C:\Öğrenci)
    p.to_str().is_some_and(|s| s.len() > 6 && s.as_bytes()[..6].eq_ignore_ascii_case(b"ftp://"))
}

/// An FTP or SFTP server's location: one that is not on this PC's disks, whose items Windows' own file calls cannot reach.
pub fn is_remote(p: &Path) -> bool {
    is_ftp(p) || crate::sftp::is_sftp(p)
}

impl FtpUrl {
    pub fn parse(s: &str) -> Option<FtpUrl> {
        let s = s.replace('\\', "/");
        let rest = s.get(..6).filter(|p| p.eq_ignore_ascii_case("ftp://")).map(|_| &s[6..])?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (cred, hostport) = match authority.rfind('@') {
            Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
            None => (None, authority),
        };
        let (user, pass) = match cred {
            Some(c) => match c.split_once(':') {
                Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
                None => (Some(c.to_string()), None),
            },
            None => (None, None),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, p.parse().ok()?),
            _ => (hostport, INTERNET_DEFAULT_FTP_PORT),
        };
        if host.is_empty() {
            return None;
        }
        let mut path = path.replace("//", "/");
        while path.len() > 1 && path.ends_with('/') {
            path.pop();
        }
        Some(FtpUrl { host: host.to_string(), port, user, pass, path })
    }
}

/// A name and a password.
type Login = (String, String);

/// What an address says about signing in: its server, and the name and password in it.
type Key = (String, u16, Option<String>, Option<String>);

/// Logins the user typed ([`set_login`]), until the program closes; never written anywhere. Every operation opens a connection of its
/// own, so one that were forgotten after the listing would be asked for again by each download.
fn logins() -> &'static Mutex<HashMap<Key, Login>> {
    static LOGINS: OnceLock<Mutex<HashMap<Key, Login>>> = OnceLock::new();
    LOGINS.get_or_init(Default::default)
}

impl FtpUrl {
    /// The whole login of the address, so that one typed again with another password is tried as typed.
    fn key(&self) -> Key {
        (self.host.to_ascii_lowercase(), self.port, self.user.clone(), self.pass.clone())
    }

    /// `host`, or `host:port` when it is not FTP's own port.
    fn server(&self) -> String {
        if self.port == INTERNET_DEFAULT_FTP_PORT { self.host.clone() } else { format!("{}:{}", self.host, self.port) }
    }
}

/// Signs in with `user` and `password` from now on, wherever `url`'s server is used with the login `url` has (or lacks).
pub fn set_login(url: &str, user: String, password: String) {
    if let Some(u) = FtpUrl::parse(url) {
        logins().lock().unwrap().insert(u.key(), (user, password));
    }
}

/// A server wants a login before its folder can be listed (issues 2149, 4785). Carried in the listing's error text, as an SFTP
/// server's question is; the address stays out of it, for it can hold a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub url: String,
    pub server: String,
    /// The name in the address: only the password is asked for.
    pub user: Option<String>,
    /// The server's answer to a password that was sent, when there was one.
    pub refused: Option<String>,
}

const MARK: &str = "\u{1}ftp:";

impl Question {
    /// The question the error text of the listing of `url` carries, if it carries one.
    pub fn decode(error: &str, url: &str) -> Option<Question> {
        let refused = match error.strip_prefix(MARK)?.split_once('\n')? {
            ("wrong", answer) => Some(answer.to_string()),
            _ => None,
        };
        let u = FtpUrl::parse(url)?;
        Some(Question { url: url.to_string(), server: u.server(), user: u.user, refused })
    }
}

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = InternetCloseHandle(self.0);
            }
        }
    }
}

/// WinINet codes live in wininet.dll's message table, which `io::Error` cannot format.
fn wininet_message(code: i32) -> Option<&'static str> {
    Some(match code {
        12002 => crate::tr::tr("zaman aşımı"),
        12007 => crate::tr::tr("sunucu adı çözülemedi"),
        12013 => crate::tr::tr("kullanıcı adı yanlış"),
        12014 => crate::tr::tr("parola yanlış"),
        12015 => crate::tr::tr("oturum açılamadı"),
        12029 => crate::tr::tr("sunucuya bağlanılamadı"),
        12030 => crate::tr::tr("bağlantı kesildi"),
        12031 => crate::tr::tr("bağlantı sunucu tarafından sıfırlandı"),
        12003 => crate::tr::tr("sunucu isteği reddetti"),
        12111 => crate::tr::tr("FTP oturumu iptal edildi"),
        _ => return None,
    })
}

fn describe(e: std::io::Error) -> String {
    match e.raw_os_error().and_then(wininet_message) {
        Some(m) => m.to_string(),
        None => e.to_string(),
    }
}

fn last_err(what: &str) -> std::io::Error {
    let e = std::io::Error::last_os_error();
    std::io::Error::new(e.kind(), format!("{what}: {}", describe(e)))
}

/// Why there is no connection.
enum Refused {
    /// The server answered no. `login`: it wants a login, or another one than it was given.
    Server { answer: String, login: bool, error: std::io::Error },
    Other(std::io::Error),
}

impl From<Refused> for std::io::Error {
    fn from(r: Refused) -> Self {
        match r {
            Refused::Server { error, .. } | Refused::Other(error) => error,
        }
    }
}

/// Whether a connection that failed with `code` failed for want of the right login. An anonymous one that is not let in is told so
/// by WinINet in the same words as a server that is full or takes no unencrypted login: there the server's answer decides.
fn wants_login(code: i32, answer: &str, anonymous: bool) -> bool {
    match code {
        12013 | 12014 => !answer.starts_with("421"),
        12003 | 12015 => anonymous && ["530", "430", "332", "532"].iter().any(|c| answer.starts_with(c)),
        _ => false,
    }
}

/// The last line the server answered with, short and without control characters: it is shown to the user.
fn last_answer() -> String {
    let (mut code, mut buf) = (0u32, vec![0u8; 4096]);
    let mut len = buf.len() as u32;
    if unsafe { InternetGetLastResponseInfoA(&mut code, Some(PSTR(buf.as_mut_ptr())), &mut len) }.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf[..(len as usize).min(buf.len())]).into_owned();
    let last = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
    last.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// (session, connection) — the session must outlive the connection; keep both.
fn connect(u: &FtpUrl) -> std::io::Result<(Handle, Handle)> {
    Ok(sign_in(u, logins().lock().unwrap().get(&u.key()).cloned())?)
}

/// [`connect`] with the login the user typed, or without one with the address's.
fn sign_in(u: &FtpUrl, typed: Option<Login>) -> Result<(Handle, Handle), Refused> {
    let agent = wide("rustyfiles");
    let session = Handle(unsafe { InternetOpenW(PCWSTR(agent.as_ptr()), INTERNET_OPEN_TYPE_PRECONFIG.0, PCWSTR::null(), PCWSTR::null(), 0) });
    if session.0.is_null() {
        return Err(Refused::Other(last_err("InternetOpen")));
    }
    let host = wide(&u.host);
    let (user, pass) = match &typed {
        Some((user, pass)) => (Some(user.as_str()), Some(pass.as_str())),
        None => (u.user.as_deref(), u.pass.as_deref()),
    };
    let (user, pass) = (user.map(wide), pass.map(wide));
    let p = |w: &Option<Vec<u16>>| w.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    let conn = Handle(unsafe {
        InternetConnectW(session.0, PCWSTR(host.as_ptr()), u.port, p(&user), p(&pass), INTERNET_SERVICE_FTP, INTERNET_FLAG_PASSIVE, None)
    });
    if conn.0.is_null() {
        let what = crate::tr::tr("FTP bağlantısı");
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or_default();
        let error = last_err(what);
        if !matches!(code, 12003 | 12013..=12015) {
            return Err(Refused::Other(error));
        }
        let answer = last_answer();
        let login = wants_login(code, &answer, user.is_none());
        // (the server's own words: WinINet has one text for a full server and for one that takes only encrypted logins)
        let error = if login || answer.is_empty() { error } else { std::io::Error::other(format!("{what}: {answer}")) };
        return Err(Refused::Server { answer, login, error });
    }
    Ok((session, conn))
}

/// Lists a remote directory.
pub fn list(url: &str) -> std::io::Result<Vec<Entry>> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    list_on(&conn, &u.path)
}

/// [`list`] for a folder on show: the error is a [`Question`] when the server wants a login.
pub fn list_or_ask(url: &str) -> std::io::Result<Vec<Entry>> {
    let u = parsed(url)?;
    let typed = logins().lock().unwrap().get(&u.key()).cloned();
    match sign_in(&u, typed.clone()) {
        Ok((_s, conn)) => list_on(&conn, &u.path),
        Err(Refused::Server { answer, login, error }) => {
            // a refused login is not tried again (unless another folder's question was answered meanwhile): a server may turn a name
            // away without asking for its password, and the next refresh has to ask for another
            let mut kept = logins().lock().unwrap();
            if typed.is_some() && kept.get(&u.key()) == typed.as_ref() {
                kept.remove(&u.key());
            }
            if !login {
                return Err(error);
            }
            let sent = typed.is_some() || u.pass.as_ref().is_some_and(|p| !p.is_empty());
            Err(std::io::Error::other(format!("{MARK}{}\n{answer}", if sent { "wrong" } else { "ask" })))
        }
        Err(e) => Err(e.into()),
    }
}

fn parsed(url: &str) -> std::io::Result<FtpUrl> {
    FtpUrl::parse(url).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("geçersiz FTP adresi")))
}

/// `name` inside the remote directory `dir` (a path on the server).
fn join(dir: &str, name: &str) -> String {
    if dir == "/" { format!("/{name}") } else { format!("{dir}/{name}") }
}

/// The address of `name` inside the directory at `dir_url`, with slashes whatever `dir_url` had (`Path::join` adds backslashes).
pub fn child_url(dir_url: &str, name: &str) -> String {
    format!("{}/{name}", dir_url.replace('\\', "/").trim_end_matches('/'))
}

fn failed(what: &str, e: windows::core::Error) -> std::io::Error {
    std::io::Error::other(format!("{what}: {}", describe(std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))))
}

/// Deletes `url`: a file, or a directory with all it holds (the server's own delete; Windows' FTP folder cannot be asked: its delete
/// through the shell's engine answers "No such interface supported", issue 223).
///
/// Only what the listing said is a directory is emptied: a server that answers a file's listing with its folder's must not have the
/// file's neighbours deleted.
pub fn delete(url: &str, is_dir: bool) -> std::io::Result<()> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    delete_on(&conn, &u.path, is_dir, 0)
}

fn delete_on(conn: &Handle, path: &str, is_dir: bool, depth: u32) -> std::io::Result<()> {
    let w = wide(path);
    if !is_dir {
        return unsafe { FtpDeleteFileW(conn.0, PCWSTR(w.as_ptr())) }.map_err(|e| failed(crate::tr::tr("FTP silme"), e));
    }
    // emptied first (the listing is read whole before anything is deleted: one search at a time on a connection)
    if depth > 64 {
        return Err(std::io::Error::other(crate::tr::tr("FTP silme: klasörler çok derin")));
    }
    for e in list_on(conn, path)? {
        delete_on(conn, &join(path, &e.name), e.is_dir(), depth + 1)?;
    }
    unsafe { FtpRemoveDirectoryW(conn.0, PCWSTR(w.as_ptr())) }.map_err(|e| failed(crate::tr::tr("FTP silme"), e))
}

/// Renames `url` to `new_name` in the same directory.
pub fn rename(url: &str, new_name: &str) -> std::io::Result<()> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    let parent = u.path.rsplit_once('/').map_or("/", |(p, _)| if p.is_empty() { "/" } else { p }).to_string();
    let (from, to) = (wide(&u.path), wide(join(&parent, new_name)));
    unsafe { FtpRenameFileW(conn.0, PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }.map_err(|e| failed(crate::tr::tr("FTP yeniden adlandırma"), e))
}

/// Makes the directory `name` inside `dir_url`.
pub fn make_dir(dir_url: &str, name: &str) -> std::io::Result<()> {
    let u = parsed(dir_url)?;
    let (_s, conn) = connect(&u)?;
    let w = wide(join(&u.path, name));
    unsafe { FtpCreateDirectoryW(conn.0, PCWSTR(w.as_ptr())) }.map_err(|e| failed(crate::tr::tr("FTP klasör oluşturma"), e))
}

fn safe_leaf_name(name: &str) -> std::io::Result<&str> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':') || c.is_control())
    {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("unsafe FTP entry name: {name:?}")));
    }
    let stem = name.split('.').next().unwrap_or(name);
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    ) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("reserved FTP entry name: {name:?}")));
    }
    Ok(name)
}

/// Downloads `url` into the local folder `dest_dir` under its own name: a file, or a directory with all it holds. Returns what was made.
pub fn download_into(url: &str, is_dir: bool, dest_dir: &Path) -> std::io::Result<std::path::PathBuf> {
    let u = parsed(url)?;
    let raw_name = u.path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("ftp");
    let name = safe_leaf_name(raw_name)?.to_string();
    let (_s, conn) = connect(&u)?;
    let local = dest_dir.join(&name);
    fetch(&conn, &u.path, is_dir, &local, 0)?;
    Ok(local)
}

fn fetch(conn: &Handle, path: &str, is_dir: bool, local: &Path, depth: u32) -> std::io::Result<()> {
    if !is_dir {
        let (remote, l) = (wide(path), wide(local));
        return unsafe { FtpGetFileW(conn.0, PCWSTR(remote.as_ptr()), PCWSTR(l.as_ptr()), false, 0, FTP_TRANSFER_TYPE_BINARY.0 | INTERNET_FLAG_RELOAD, None) }
            .map_err(|e| failed(crate::tr::tr("FTP indirme"), e));
    }
    if depth > 64 {
        return Err(std::io::Error::other(crate::tr::tr("FTP indirme: klasörler çok derin")));
    }
    std::fs::create_dir_all(local)?;
    for e in list_on(conn, path)? {
        // a name that could step out of the folder or that Windows cannot make is left out, the rest is still downloaded
        // (one odd name on a Linux server, like "notes:1" or "aux.c", used to stop the whole download)
        let Ok(leaf) = safe_leaf_name(&e.name) else {
            log::warn!("ftp download: left out {:?} in {path}", e.name);
            continue;
        };
        fetch(conn, &join(path, leaf), e.is_dir(), &local.join(leaf), depth + 1)?;
    }
    Ok(())
}

/// Uploads the local file or folder `local` into the remote directory `dir_url` (a folder with all it holds; one that is already
/// there is written into).
pub fn upload_tree(local: &Path, dir_url: &str) -> std::io::Result<()> {
    let name = local.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("dosya adı yok")))?.to_string_lossy().into_owned();
    upload_tree_as(local, dir_url, &name)
}

/// [`upload_tree`] under the name `name` (a copy kept beside an item of the same name: "name (2).txt").
pub fn upload_tree_as(local: &Path, dir_url: &str, name: &str) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("FTP upload: {name}: not a name in one folder")));
    }
    if !local.is_dir() {
        return upload_as(local, dir_url, name);
    }
    let name = name.to_string();
    if let Err(e) = make_dir(dir_url, &name) {
        // (already there: written into; anything else shows when its files fail)
        log::debug!("ftp mkdir {name}: {e}");
    }
    let inner = child_url(dir_url, &name);
    for e in std::fs::read_dir(local)? {
        upload_tree(&e?.path(), &inner)?;
    }
    Ok(())
}

/// What to hand WinINet to list the folder at `path`: the folder to change into first (if any) and the search pattern. A folder
/// whose name has a space is listed through `FtpSetCurrentDirectoryW` and the pattern `*` (issue 3243: `"{path}/*"` with a space in
/// it came back as ERROR_NO_MORE_FILES, which `list_on` took for an empty folder, though the server had the files).
fn list_plan(path: &str) -> (Option<&str>, String) {
    if path == "/" {
        (None, "/*".to_string())
    } else if path.contains(' ') {
        (Some(path), "*".to_string())
    } else {
        (None, format!("{path}/*"))
    }
}

fn list_on(conn: &Handle, path: &str) -> std::io::Result<Vec<Entry>> {
    let (cd, pattern) = list_plan(path);
    // (if the change fails the old way is tried, so that a server that refuses CWD for this folder lists as it did before)
    let pattern = match cd.map(|dir| wide(dir)) {
        Some(dir) if unsafe { FtpSetCurrentDirectoryW(conn.0, PCWSTR(dir.as_ptr())) }.is_ok() => wide(pattern),
        Some(_) => wide(format!("{path}/*")),
        None => wide(pattern),
    };
    let mut data = WIN32_FIND_DATAW::default();
    let find = Handle(unsafe {
        FtpFindFirstFileW(conn.0, PCWSTR(pattern.as_ptr()), Some(&mut data), INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE, None)
    });
    let mut out = Vec::new();
    if find.0.is_null() {
        let e = std::io::Error::last_os_error();
        // ERROR_NO_MORE_FILES (18): empty directory
        if e.raw_os_error() == Some(18) {
            return Ok(out);
        }
        return Err(std::io::Error::new(e.kind(), crate::tr::tr("FTP listeleme: {error}").replace("{error}", &describe(e))));
    }
    loop {
        if let Some(e) = crate::listing::to_entry(&data) {
            out.push(e);
        }
        if unsafe { InternetFindNextFileW(find.0, &mut data as *mut _ as *mut _) }.is_err() {
            break;
        }
    }
    Ok(out)
}

/// Downloads `url` (a file) to `dest`.
pub fn download(url: &str, dest: &Path) -> std::io::Result<()> {
    let u = FtpUrl::parse(url).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("geçersiz FTP adresi")))?;
    let (_s, conn) = connect(&u)?;
    let remote = wide(&u.path);
    let local = wide(dest);
    unsafe {
        FtpGetFileW(
            conn.0,
            PCWSTR(remote.as_ptr()),
            PCWSTR(local.as_ptr()),
            false,
            0,
            FTP_TRANSFER_TYPE_BINARY.0 | INTERNET_FLAG_RELOAD,
            None,
        )
    }
    .map_err(|e| std::io::Error::other(format!("FTP indirme: {}", describe(std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)))))
}

/// Uploads a local file into the remote directory `dir_url`.
pub fn upload(local: &Path, dir_url: &str) -> std::io::Result<()> {
    let name = local.file_name().ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("dosya adı yok")))?;
    upload_as(local, dir_url, &name.to_string_lossy())
}

/// Uploads a local file into the remote directory `dir_url` under the name `name`.
fn upload_as(local: &Path, dir_url: &str, name: &str) -> std::io::Result<()> {
    let u = FtpUrl::parse(dir_url).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("geçersiz FTP adresi")))?;
    let (_s, conn) = connect(&u)?;
    let remote_path = if u.path == "/" { format!("/{name}") } else { format!("{}/{name}", u.path) };
    let remote = wide(&remote_path);
    let l = wide(local);
    unsafe { FtpPutFileW(conn.0, PCWSTR(l.as_ptr()), PCWSTR(remote.as_ptr()), FTP_TRANSFER_TYPE_BINARY, None) }
        .map_err(|e| std::io::Error::other(crate::tr::tr("FTP yükleme: {error}").replace("{error}", &describe(std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_address_has_slashes_whatever_the_folder_had() {
        assert_eq!(child_url(r"ftp://h:21\DCIM", "a b.jpg"), "ftp://h:21/DCIM/a b.jpg");
        assert_eq!(child_url("ftp://h/", "x"), "ftp://h/x");
        assert_eq!(join("/", "x"), "/x");
        assert_eq!(join("/a", "x"), "/a/x");
    }

    #[test]
    fn a_folder_with_a_space_is_listed_from_inside_it() {
        // issue 3243
        assert_eq!(list_plan("/"), (None, "/*".to_string()));
        assert_eq!(list_plan("/IMPRESSORAS"), (None, "/IMPRESSORAS/*".to_string()));
        assert_eq!(list_plan("/_MODULOS/CAIXA TOTEM ANDROID"), (Some("/_MODULOS/CAIXA TOTEM ANDROID"), "*".to_string()));
    }

    #[test]
    fn parse_urls() {
        let u = FtpUrl::parse("ftp://user:pw@example.com:2121/pub/dir/").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.user.as_deref(), u.pass.as_deref(), u.path.as_str()), ("example.com", 2121, Some("user"), Some("pw"), "/pub/dir"));
        let u = FtpUrl::parse(r"ftp://example.com\pub\x").unwrap();
        assert_eq!((u.port, u.path.as_str(), u.user), (21, "/pub/x", None));
        assert_eq!(FtpUrl::parse("ftp://h").unwrap().path, "/");
        assert!(FtpUrl::parse("http://h").is_none());
        assert!(is_ftp(Path::new("FTP://h/x")));
        assert!(!is_ftp(Path::new(r"C:\Öğrenci")));
        assert!(!is_ftp(Path::new(r"C:\aaç")));
    }

    #[test]
    fn safe_leaf_name_rejects_traversal_and_reserved_names() {
        assert_eq!(safe_leaf_name("report.pdf").unwrap(), "report.pdf");
        assert_eq!(safe_leaf_name("my folder").unwrap(), "my folder");
        for bad in ["", ".", "..", "a/b", r"a\b", r"..\..\evil", "C:evil", "CON", "nul.txt", "foo.", "foo ", "a\0b"] {
            assert!(safe_leaf_name(bad).is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn only_a_refused_login_asks_for_one() {
        // what WinINet and the servers said when they were tried
        assert!(wants_login(12014, "530 Login incorrect.", false));
        assert!(wants_login(12015, "530 Login incorrect.", true), "no anonymous login");
        assert!(wants_login(12003, "530 This server does not allow anonymous", true));
        assert!(!wants_login(12015, "421 Too many connections", true));
        assert!(!wants_login(12014, "421 Too many connections", false));
        assert!(!wants_login(12003, "530 Non-anonymous sessions must use encryption.", false), "no password would help");
        assert!(!wants_login(12003, "503 Use AUTH first.", true));
        assert!(!wants_login(12029, "", true), "no server there");
    }

    #[test]
    fn a_question_leaves_the_password_out_of_its_text() {
        let q = Question::decode(&format!("{MARK}ask\n"), "ftp://me@h:2121/a").unwrap();
        assert_eq!((q.server.as_str(), q.user.as_deref(), q.refused), ("h:2121", Some("me"), None));
        let q = Question::decode(&format!("{MARK}wrong\n530 No"), "ftp://h/a").unwrap();
        assert_eq!((q.server.as_str(), q.user, q.refused.as_deref()), ("h", None, Some("530 No")));
        assert_eq!(Question::decode("FTP: 530 No", "ftp://h/a"), None);
    }

    /// A server that answers logins only, for as many connections as come; `me` with the password `right` gets in.
    fn login_server() -> u16 {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut out = s.try_clone().unwrap();
                    let _ = out.write_all(b"220 hi\r\n");
                    let mut user = String::new();
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        let answer = match line.split_once(' ').unwrap_or((&line, "")) {
                            ("USER", "stranger") => "530 No such user.",
                            ("USER", u) => {
                                user = u.to_string();
                                "331 password please"
                            }
                            ("PASS", "right") if user == "me" => "230 in",
                            ("PASS", _) => "530 Login incorrect.",
                            _ => "500 no",
                        };
                        if out.write_all(format!("{answer}\r\n").as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        port
    }

    /// Issues 2149 and 4785: a server that wants a login said "wrong password" and nothing asked for one.
    #[test]
    fn a_login_is_asked_for_and_then_used_by_everything() {
        let port = login_server();
        for url in [format!("ftp://127.0.0.1:{port}/d"), format!("ftp://me@127.0.0.1:{port}/d")] {
            let asked = || Question::decode(&list_or_ask(&url).unwrap_err().to_string(), &url);
            assert_eq!(asked().expect("asks").refused, None, "{url}: nothing was typed yet");
            // (a transfer to it cannot ask: it says what is wrong in words)
            assert!(Question::decode(&list(&url).unwrap_err().to_string(), &url).is_none());
            set_login(&url, "me".into(), "bad".into());
            assert_eq!(asked().expect("asks again").refused.as_deref(), Some("530 Login incorrect."));
            assert_eq!(asked().expect("asks").refused, None, "a refused login is not kept");
            set_login(&url, "stranger".into(), "right".into());
            assert!(list_or_ask(&url).unwrap_err().to_string().contains("530 No such user."), "the server's own words");
            assert_eq!(asked().expect("asks again").refused, None, "a name turned away is not kept either");
            set_login(&url, "me".into(), "right".into());
            assert!(connect(&parsed(&url).unwrap()).is_ok());
            assert!(connect(&parsed(&child_url(&url, "a.txt")).unwrap()).is_ok(), "an item of the folder");
            assert!(asked().is_none(), "signed in: what fails now is the listing, which this server has not");
        }
        // an address typed with a password of its own is tried as typed
        assert!(connect(&parsed(&format!("ftp://me:bad@127.0.0.1:{port}/d")).unwrap()).is_err());
    }

    /// Needs a local server: `python -m pyftpdlib -p 2121 -d <dir>` and RF_FTP_TEST=ftp://127.0.0.1:2121
    #[test]
    fn live_server() {
        let Ok(base) = std::env::var("RF_FTP_TEST") else { return };
        let entries = list(&base).expect("list");
        eprintln!("{:?}", entries.iter().map(|e| e.name.to_string()).collect::<Vec<_>>());
        assert!(!entries.is_empty());
        let file = entries.iter().find(|e| !e.is_dir()).expect("a file");
        let dest = std::env::temp_dir().join(format!("rf-ftp-{}", file.name));
        download(&format!("{base}/{}", file.name), &dest).expect("download");
        assert_eq!(std::fs::metadata(&dest).unwrap().len(), file.size);
        let _ = std::fs::remove_file(dest);
    }
}
