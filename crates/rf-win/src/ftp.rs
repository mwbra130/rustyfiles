//! FTP browsing and transfers through WinINet (built into Windows: no extra dependency, uses
//! the system proxy settings). Locations are `ftp://[user[:pass]@]host[:port]/path` strings;
//! inside the app they travel as `PathBuf`s, so backslashes that `Path::join` adds are
//! normalized here. Blocking: call off the UI thread.

use std::collections::HashMap;
use std::cell::OnceCell;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rf_core::Entry;
use windows::Win32::Networking::WinInet::{
    FTP_FLAGS, FTP_TRANSFER_TYPE_ASCII, FTP_TRANSFER_TYPE_BINARY, FtpCommandA, FtpCreateDirectoryA, FtpCreateDirectoryW, FtpDeleteFileA,
    FtpDeleteFileW, FtpFindFirstFileA, FtpFindFirstFileW, FtpGetFileW, FtpOpenFileA, FtpPutFileW, FtpRemoveDirectoryA, FtpRemoveDirectoryW,
    FtpRenameFileA, FtpRenameFileW, FtpSetCurrentDirectoryA, FtpSetCurrentDirectoryW, INTERNET_DEFAULT_FTP_PORT,
    INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_PASSIVE, INTERNET_FLAG_RELOAD, INTERNET_OPEN_TYPE_PRECONFIG,
    INTERNET_SERVICE_FTP, InternetCloseHandle, InternetConnectW, InternetFindNextFileA, InternetFindNextFileW, InternetGetLastResponseInfoA,
    InternetOpenW, InternetReadFile, InternetWriteFile,
};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Globalization::{CP_ACP, CP_UTF8, GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
use windows::Win32::Storage::FileSystem::{WIN32_FIND_DATAA, WIN32_FIND_DATAW};
use windows::core::{BOOL, PCSTR, PCWSTR, PSTR};

use crate::sftp::{FOLDER, Seen};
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

/// A connection, and whether its server takes names in UTF-8 (asked the first time it matters).
struct Conn {
    h: Handle,
    utf8: OnceCell<bool>,
}

impl Conn {
    /// Whether the server takes and lists names in UTF-8. Every server that knows the command has that on afterwards; one that does
    /// not know it refuses it.
    fn utf8(&self) -> bool {
        *self.utf8.get_or_init(|| unsafe { FtpCommandA(self.h.0, false, FTP_TRANSFER_TYPE_ASCII, PCSTR(c"OPTS UTF8 ON".as_ptr().cast()), None, None) }.is_ok())
    }

    /// `path` for the calls ending in A, which send its bytes as they are. The ones ending in W turn a name into the system's code
    /// page first, and what that lacks into "?": on a PC set to English a Chinese name was sent as "??". None: the W calls do (a
    /// plain ASCII name, or an older server and a name the code page has).
    fn utf8_name(&self, path: &str) -> std::io::Result<Option<Vec<u8>>> {
        if path.is_ascii() {
            return Ok(None);
        }
        if self.utf8() {
            return Ok(Some(path.bytes().chain(std::iter::once(0)).collect()));
        }
        if in_system_code_page(path) {
            return Ok(None);
        }
        Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, crate::tr::tr("sunucu bu addaki karakterleri desteklemiyor")))
    }

    /// The server's last word on a transfer. A disk that fills up is told after the data, when every call has already succeeded.
    fn transfer_result(&self) -> std::io::Result<()> {
        let (mut code, mut buf) = (0u32, vec![0u8; 4096]);
        let mut len = buf.len() as u32;
        if unsafe { InternetGetLastResponseInfoA(&mut code, Some(PSTR(buf.as_mut_ptr())), &mut len) }.is_err() {
            return Ok(());
        }
        match refusal(&String::from_utf8_lossy(&buf[..(len as usize).min(buf.len())])) {
            Some(why) => Err(std::io::Error::other(why)),
            None => Ok(()),
        }
    }
}

/// The last line of a server's answer, if it says that the command failed (4xx and 5xx).
fn refusal(answer: &str) -> Option<String> {
    let last = answer.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let b = last.as_bytes();
    (b.len() >= 3 && matches!(b[0], b'4' | b'5') && b[1].is_ascii_digit() && b[2].is_ascii_digit()).then(|| last.to_string())
}

/// Whether the system's code page has every character of `s`, so that the W calls send it whole.
fn in_system_code_page(s: &str) -> bool {
    if unsafe { GetACP() } == CP_UTF8 {
        return true;
    }
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut lost = BOOL(0);
    let n = unsafe { WideCharToMultiByte(CP_ACP, WC_NO_BEST_FIT_CHARS, &w, None, PCSTR::null(), Some(&mut lost)) };
    n > 0 && !lost.as_bool()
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
fn connect(u: &FtpUrl) -> std::io::Result<(Handle, Conn)> {
    Ok(sign_in(u, logins().lock().unwrap().get(&u.key()).cloned())?)
}

/// [`connect`] with the login the user typed, or without one with the address's.
fn sign_in(u: &FtpUrl, typed: Option<Login>) -> Result<(Handle, Conn), Refused> {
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
    Ok((session, Conn { h: conn, utf8: OnceCell::new() }))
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
            // A busy server refused the connection, not the login the next download needs (issue 6438).
            if answer.starts_with("421") {
                return Err(error);
            }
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
    delete_on(&conn, &u.path, is_dir, 0, None, &mut Vec::new())
}

/// [`delete`] for an item a cut has moved away, as [`crate::sftp::delete_seen`]. A file that was cut by itself has no listing to be
/// compared with (FTP has no question about one item) and goes as it is.
pub(crate) fn delete_seen(url: &str, is_dir: bool, seen: &Seen) -> std::io::Result<Vec<String>> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    let mut stayed = Vec::new();
    delete_on(&conn, &u.path, is_dir, 0, Some(seen), &mut stayed)?;
    Ok(stayed)
}

/// What the listing says of an item, to know it again (see [`Seen`]).
fn stamp(e: &Entry) -> (Option<u64>, Option<i64>) {
    if e.is_dir() { FOLDER } else { (Some(e.size), Some(e.modified_ms)) }
}

fn delete_on(conn: &Conn, path: &str, is_dir: bool, depth: u32, seen: Option<&Seen>, stayed: &mut Vec<String>) -> std::io::Result<()> {
    let (w, n) = (wide(path), conn.utf8_name(path)?);
    if !is_dir {
        return match &n {
            Some(n) => unsafe { FtpDeleteFileA(conn.h.0, PCSTR(n.as_ptr())) },
            None => unsafe { FtpDeleteFileW(conn.h.0, PCWSTR(w.as_ptr())) },
        }
        .map_err(|e| failed(crate::tr::tr("FTP silme"), e));
    }
    // emptied first (the listing is read whole before anything is deleted: one search at a time on a connection)
    if depth > 64 {
        return Err(std::io::Error::other(crate::tr::tr("FTP silme: klasörler çok derin")));
    }
    let before = stayed.len();
    for e in list_on(conn, path)? {
        let inner = join(path, &e.name);
        if seen.is_some_and(|s| s.get(&inner) != Some(&stamp(&e))) {
            stayed.push(inner);
            continue;
        }
        delete_on(conn, &inner, e.is_dir(), depth + 1, seen, stayed)?;
    }
    if stayed.len() > before {
        return Ok(());
    }
    match &n {
        Some(n) => unsafe { FtpRemoveDirectoryA(conn.h.0, PCSTR(n.as_ptr())) },
        None => unsafe { FtpRemoveDirectoryW(conn.h.0, PCWSTR(w.as_ptr())) },
    }
    .map_err(|e| failed(crate::tr::tr("FTP silme"), e))
}

/// Renames `url` to `new_name` in the same directory.
pub fn rename(url: &str, new_name: &str) -> std::io::Result<()> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    let parent = u.path.rsplit_once('/').map_or("/", |(p, _)| if p.is_empty() { "/" } else { p }).to_string();
    let to = join(&parent, new_name);
    // (one of the two is not ASCII: both go the same way)
    match (conn.utf8_name(&u.path)?, conn.utf8_name(&to)?) {
        (None, None) => {
            let (from, to) = (wide(&u.path), wide(&to));
            unsafe { FtpRenameFileW(conn.h.0, PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }
        }
        _ => {
            let (from, to) = (format!("{}\0", u.path), format!("{to}\0"));
            unsafe { FtpRenameFileA(conn.h.0, PCSTR(from.as_ptr()), PCSTR(to.as_ptr())) }
        }
    }
    .map_err(|e| failed(crate::tr::tr("FTP yeniden adlandırma"), e))
}

/// Makes the directory `name` inside `dir_url`.
pub fn make_dir(dir_url: &str, name: &str) -> std::io::Result<()> {
    let u = parsed(dir_url)?;
    let (_s, conn) = connect(&u)?;
    let path = join(&u.path, name);
    match conn.utf8_name(&path)? {
        Some(n) => unsafe { FtpCreateDirectoryA(conn.h.0, PCSTR(n.as_ptr())) },
        None => {
            let w = wide(&path);
            unsafe { FtpCreateDirectoryW(conn.h.0, PCWSTR(w.as_ptr())) }
        }
    }
    .map_err(|e| failed(crate::tr::tr("FTP klasör oluşturma"), e))
}

/// Whether the remote directory `dir_url` holds a directory `name` that can be entered.
fn is_dir(dir_url: &str, name: &str) -> bool {
    let Ok(u) = parsed(dir_url) else { return false };
    let Ok((_s, conn)) = connect(&u) else { return false };
    let path = join(&u.path, name);
    match conn.utf8_name(&path) {
        Ok(Some(n)) => unsafe { FtpSetCurrentDirectoryA(conn.h.0, PCSTR(n.as_ptr())) }.is_ok(),
        Ok(None) => {
            let w = wide(&path);
            unsafe { FtpSetCurrentDirectoryW(conn.h.0, PCWSTR(w.as_ptr())) }.is_ok()
        }
        Err(_) => false,
    }
}

fn safe_leaf_name(name: &str) -> std::io::Result<&str> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') || c.is_control())
    {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("unsafe FTP entry name: {name:?}")));
    }
    if rf_core::rename::is_device_name(name) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("reserved FTP entry name: {name:?}")));
    }
    Ok(name)
}

// A second name on the server can mean the same file here (#1716). Check the actual
// destination, including files from an earlier item of the same cut.
fn download_target(dir: &Path, name: &str) -> std::io::Result<std::path::PathBuf> {
    let local = dir.join(safe_leaf_name(name)?);
    match local.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(local),
        Err(e) => Err(e),
        Ok(_) => {
            let msg = crate::tr::tr("{name}: an item of this name is already copied (Windows does not tell names apart by case)");
            Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, msg.replace("{name}", name)))
        }
    }
}

/// Downloads `url` into the local folder `dest_dir` under its own name: a file, or a directory with all it holds. Returns what was made.
pub fn download_into(url: &str, is_dir: bool, dest_dir: &Path) -> std::io::Result<std::path::PathBuf> {
    download_checked(url, is_dir, dest_dir).map(|f| f.path)
}

pub(crate) fn download_checked(url: &str, is_dir: bool, dest_dir: &Path) -> std::io::Result<crate::sftp::Fetched> {
    let u = parsed(url)?;
    crate::fileops::refuse_look_alike(dest_dir).map_err(std::io::Error::other)?;
    let raw_name = u.path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or("ftp");
    let local = download_target(dest_dir, raw_name)?;
    let (_s, conn) = connect(&u)?;
    let (mut left_out, mut seen) = (Vec::new(), Seen::new());
    fetch(&conn, &u.path, is_dir, &local, 0, &mut left_out, &mut seen)?;
    Ok(crate::sftp::Fetched { path: local, left_out, seen })
}

fn fetch(conn: &Conn, path: &str, is_dir: bool, local: &Path, depth: u32, left_out: &mut Vec<String>, seen: &mut Seen) -> std::io::Result<()> {
    if !is_dir {
        return get_file(conn, path, local);
    }
    if depth > 64 {
        return Err(std::io::Error::other(crate::tr::tr("FTP indirme: klasörler çok derin")));
    }
    std::fs::create_dir_all(local)?;
    for e in list_on(conn, path)? {
        let inner = join(path, &e.name);
        match download_target(local, &e.name) {
            Ok(to) => {
                seen.insert(inner.clone(), stamp(&e));
                fetch(conn, &inner, e.is_dir(), &to, depth + 1, left_out, seen)?
            }
            // Keep copying siblings, but a cut must not delete this folder on the server (#223).
            Err(err) if matches!(err.kind(), std::io::ErrorKind::InvalidInput | std::io::ErrorKind::AlreadyExists) => {
                log::warn!("ftp download: left out {:?} in {path}", e.name);
                left_out.push(inner);
            }
            Err(err) => return Err(err),
        }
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
    let mut skipped = crate::sftp::SkippedLinks::default();
    put_tree(local, dir_url, name, &mut skipped)?;
    skipped.finish()
}

fn put_tree(local: &Path, dir_url: &str, name: &str, skipped: &mut crate::sftp::SkippedLinks) -> std::io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("FTP upload: {name}: not a name in one folder")));
    }
    // (taken as written, as the delete after a move takes it: `Studio Inc` went up as `Studio Inc.`, which was then deleted here)
    let local = &*crate::wide::exact(local);
    if !local.is_dir() {
        return upload_as(local, dir_url, name);
    }
    let name = name.to_string();
    if let Err(e) = make_dir(dir_url, &name) {
        // (already there: written into. Anything else is a failure at once: an empty folder has no file whose upload would fail, and a
        // move then deleted the folder here)
        if !is_dir(dir_url, &name) {
            return Err(e);
        }
        log::debug!("ftp mkdir {name}: {e}");
    }
    let inner = child_url(dir_url, &name);
    for e in std::fs::read_dir(local)? {
        let e = e?;
        if skipped.include(&e)? {
            put_tree(&e.path(), &inner, &e.file_name().to_string_lossy(), skipped)?;
        }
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

fn list_on(conn: &Conn, path: &str) -> std::io::Result<Vec<Entry>> {
    if conn.utf8() {
        return list_utf8(conn, path);
    }
    conn.utf8_name(path)?;
    let (cd, pattern) = list_plan(path);
    // (if the change fails the old way is tried, so that a server that refuses CWD for this folder lists as it did before)
    let pattern = match cd.map(|dir| wide(dir)) {
        Some(dir) if unsafe { FtpSetCurrentDirectoryW(conn.h.0, PCWSTR(dir.as_ptr())) }.is_ok() => wide(pattern),
        Some(_) => wide(format!("{path}/*")),
        None => wide(pattern),
    };
    let mut data = WIN32_FIND_DATAW::default();
    let find = Handle(unsafe {
        FtpFindFirstFileW(conn.h.0, PCWSTR(pattern.as_ptr()), Some(&mut data), INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE, None)
    });
    let mut out = Vec::new();
    if find.0.is_null() {
        return nothing_found();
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

/// The answer when a listing's first item was not found: an empty directory, or why there is no list.
fn nothing_found() -> std::io::Result<Vec<Entry>> {
    let e = std::io::Error::last_os_error();
    // ERROR_NO_MORE_FILES (18): empty directory
    if e.raw_os_error() == Some(18) {
        return Ok(Vec::new());
    }
    Err(std::io::Error::new(e.kind(), crate::tr::tr("FTP listeleme: {error}").replace("{error}", &describe(e))))
}

/// [`list_on`] for a server whose names are in UTF-8 (the W calls read them in the system's code page).
fn list_utf8(conn: &Conn, path: &str) -> std::io::Result<Vec<Entry>> {
    let (cd, pattern) = list_plan(path);
    let pattern = match cd.map(|dir| format!("{dir}\0")) {
        Some(dir) if unsafe { FtpSetCurrentDirectoryA(conn.h.0, PCSTR(dir.as_ptr())) }.is_ok() => format!("{pattern}\0"),
        Some(_) => format!("{path}/*\0"),
        None => format!("{pattern}\0"),
    };
    let mut data = WIN32_FIND_DATAA::default();
    let find = Handle(unsafe {
        FtpFindFirstFileA(conn.h.0, PCSTR(pattern.as_ptr()), Some(&mut data), INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE, None)
    });
    if find.0.is_null() {
        return nothing_found();
    }
    let mut out = Vec::new();
    loop {
        out.extend(crate::listing::to_entry(&wide_find_data(&data)));
        if unsafe { InternetFindNextFileA(find.0, &mut data as *mut _ as *mut _) }.is_err() {
            break;
        }
    }
    Ok(out)
}

/// `d` with its name read as UTF-8. A name that is not (put there by a program that sent another encoding) is read in the system's
/// code page, as every name was.
fn wide_find_data(d: &WIN32_FIND_DATAA) -> WIN32_FIND_DATAW {
    let raw: Vec<u8> = d.cFileName.iter().map(|c| *c as u8).take_while(|c| *c != 0).collect();
    let name = crate::encoding::decode_ini_ansi(&raw, CP_ACP);
    let mut w = WIN32_FIND_DATAW {
        dwFileAttributes: d.dwFileAttributes,
        ftCreationTime: d.ftCreationTime,
        ftLastAccessTime: d.ftLastAccessTime,
        ftLastWriteTime: d.ftLastWriteTime,
        nFileSizeHigh: d.nFileSizeHigh,
        nFileSizeLow: d.nFileSizeLow,
        ..Default::default()
    };
    // (never longer than the bytes it came from; the last place stays 0)
    for (to, c) in w.cFileName.iter_mut().take(259).zip(name.encode_utf16()) {
        *to = c;
    }
    w
}

/// Downloads the file at `path` on the server to `local`.
fn get_file(conn: &Conn, path: &str, local: &Path) -> std::io::Result<()> {
    let what = crate::tr::tr("FTP indirme");
    if let Some(name) = conn.utf8_name(path)? {
        // (`FtpGetFileA` would take the local path in the code page too)
        let from = open_file(conn, &name, GENERIC_READ.0).map_err(|e| failed(what, e))?;
        let mut to = std::fs::File::create(local)?;
        let mut copy = || -> std::io::Result<()> {
            let mut buf = vec![0u8; BLOCK];
            loop {
                let mut n = 0;
                unsafe { InternetReadFile(from.0, buf.as_mut_ptr().cast(), BLOCK as u32, &mut n) }.map_err(|e| failed(what, e))?;
                if n == 0 {
                    return Ok(());
                }
                to.write_all(&buf[..n as usize])?;
            }
        };
        let r = copy();
        drop((from, to));
        let r = r.and_then(|()| conn.transfer_result());
        if r.is_err() {
            // half a file is not left behind as if it were the whole one
            let _ = std::fs::remove_file(local);
        }
        return r;
    }
    let (remote, l) = (wide(path), wide(local));
    unsafe { FtpGetFileW(conn.h.0, PCWSTR(remote.as_ptr()), PCWSTR(l.as_ptr()), false, 0, FTP_TRANSFER_TYPE_BINARY.0 | INTERNET_FLAG_RELOAD, None) }
        .map_err(|e| failed(what, e))
}

/// How much a transfer reads and writes at a time.
const BLOCK: usize = 64 * 1024;

/// Opens the file `name` (UTF-8, ending in 0) on the server. The connection does nothing else until the handle is dropped.
fn open_file(conn: &Conn, name: &[u8], access: u32) -> windows::core::Result<Handle> {
    let h = Handle(unsafe { FtpOpenFileA(conn.h.0, PCSTR(name.as_ptr()), access, FTP_FLAGS(FTP_TRANSFER_TYPE_BINARY.0 | INTERNET_FLAG_RELOAD), None) });
    if h.0.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(h) }
}

/// Downloads `url` (a file) to `dest`.
pub fn download(url: &str, dest: &Path) -> std::io::Result<()> {
    let u = parsed(url)?;
    let (_s, conn) = connect(&u)?;
    get_file(&conn, &u.path, dest)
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
    let error = |e: std::io::Error| std::io::Error::other(crate::tr::tr("FTP yükleme: {error}").replace("{error}", &describe(e)));
    let os_error = |e: windows::core::Error| error(std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF));
    if let Some(name) = conn.utf8_name(&remote_path).map_err(error)? {
        // (`FtpPutFileA` would take the local path in the code page too)
        let mut from = std::fs::File::open(local)?;
        let to = open_file(&conn, &name, GENERIC_WRITE.0).map_err(os_error)?;
        let mut buf = vec![0u8; BLOCK];
        loop {
            let n = from.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let mut sent = 0;
            while sent < n {
                let mut w = 0;
                unsafe { InternetWriteFile(to.0, buf[sent..n].as_ptr().cast(), (n - sent) as u32, &mut w) }.map_err(os_error)?;
                if w == 0 {
                    return Err(error(std::io::ErrorKind::WriteZero.into()));
                }
                sent += w as usize;
            }
        }
        // (closing ends the file; the server's answer comes then)
        drop(to);
        return conn.transfer_result().map_err(error);
    }
    let remote = wide(&remote_path);
    let l = wide(local);
    unsafe { FtpPutFileW(conn.h.0, PCWSTR(l.as_ptr()), PCWSTR(remote.as_ptr()), FTP_TRANSFER_TYPE_BINARY, None) }.map_err(os_error)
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
    fn a_failed_transfer_is_read_from_the_servers_last_line() {
        assert_eq!(refusal("150 go\r\n552 disk full\r\n").as_deref(), Some("552 disk full"));
        assert_eq!(refusal("421 bye").as_deref(), Some("421 bye"));
        for fine in ["", "226 done\r\n", "550 no\r\n226 done\r\n", "55", "5 files", "çok"] {
            assert_eq!(refusal(fine), None, "{fine:?}");
        }
    }

    #[test]
    fn a_listed_name_is_read_as_utf8() {
        let data = |raw: &[u8]| {
            let mut d = WIN32_FIND_DATAA { nFileSizeLow: 7, ..Default::default() };
            for (to, c) in d.cFileName.iter_mut().zip(raw) {
                *to = *c as _;
            }
            crate::listing::to_entry(&wide_find_data(&d)).unwrap()
        };
        assert_eq!((&*data("远程 é.txt".as_bytes()).name, data("远程 é.txt".as_bytes()).size), ("远程 é.txt", 7));
        // another program's bytes: some name, not a crash and not nothing
        assert!(data(b"caf\xE9.txt").name.starts_with("caf"));
    }

    #[test]
    fn a_name_the_code_page_lacks_is_known() {
        assert!(in_system_code_page("report (2).txt"));
        // no code page but UTF-8 has these together
        assert_eq!(in_system_code_page("远程 ğ ไทย"), unsafe { GetACP() } == CP_UTF8);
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
        for bad in ["", ".", "..", "a/b", r"a\b", r"..\..\evil", "C:evil", "CON", "COM²", "conin$.txt", "nul.txt", "foo.", "foo ", "a\0b"] {
            assert!(safe_leaf_name(bad).is_err(), "expected {bad:?} to be rejected");
        }
    }

    #[test]
    fn a_second_ftp_item_cannot_replace_the_first_copy() {
        let dir = std::env::temp_dir().join(format!("rf-ftp-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = download_target(&dir, "Readme.txt").unwrap();
        std::fs::write(&first, b"first").unwrap();
        assert_eq!(download_target(&dir, "Readme.txt").unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        if dir.join("README.txt").exists() {
            assert_eq!(download_target(&dir, "README.txt").unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        }
        for name in ["notes:1", "aux.c", "what?.txt"] {
            assert_eq!(download_target(&dir, name).unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        }
        assert_eq!(download_target(&dir, "other.txt").unwrap(), dir.join("other.txt"));
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        std::fs::remove_dir_all(dir).unwrap();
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
                            ("USER", "busy") => "421 Too many connections.",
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

    #[test]
    fn a_busy_server_does_not_cost_the_next_download_its_login() {
        let url = format!("ftp://127.0.0.1:{}/d", login_server());
        set_login(&url, "busy".into(), "right".into());
        let error = list_or_ask(&url).unwrap_err().to_string();
        assert!(error.contains("421 Too many connections"), "{error}");
        let child = parsed(&child_url(&url, "a.txt")).unwrap();
        let login = logins().lock().unwrap().remove(&child.key());
        assert_eq!(login, Some(("busy".into(), "right".into())));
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

    /// A server that takes every upload and keeps the text of the files.
    fn upload_server() -> (u16, std::sync::Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let got = std::sync::Arc::new(Mutex::new(Vec::new()));
        let kept = got.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let kept = kept.clone();
                std::thread::spawn(move || {
                    let mut out = s.try_clone().unwrap();
                    let data = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                    let p = data.local_addr().unwrap().port();
                    let _ = out.write_all(b"220 hi\r\n");
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        let answer = match line.split(' ').next().unwrap_or_default() {
                            "USER" => "331 password please".to_string(),
                            "PASS" => "230 in".into(),
                            "TYPE" => "200 ok".into(),
                            "CWD" => "250 ok".into(),
                            "PWD" => "257 \"/\"".into(),
                            "MKD" => "257 made".into(),
                            "PASV" => format!("227 Entering Passive Mode (127,0,0,1,{},{})", p >> 8, p & 255),
                            "STOR" => {
                                let _ = out.write_all(b"150 send\r\n");
                                let mut text = String::new();
                                data.accept().unwrap().0.read_to_string(&mut text).unwrap();
                                kept.lock().unwrap().push(text);
                                "226 done".into()
                            }
                            _ => "500 no".into(),
                        };
                        if out.write_all(format!("{answer}\r\n").as_bytes()).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (port, got)
    }

    /// A move deletes the item here once it is up: what went up has to be that item.
    #[test]
    fn a_name_with_a_dot_or_a_space_at_its_end_is_uploaded_and_not_the_one_beside_it() {
        crate::wide::twins::Twins::each("ftp", |t| {
            let (port, got) = upload_server();
            let url = format!("ftp://127.0.0.1:{port}/up");
            let texts = || {
                let mut texts = std::mem::take(&mut *got.lock().unwrap());
                texts.sort();
                texts
            };
            upload_tree(&t.picked, &url).unwrap();
            assert_eq!(texts(), ["picked"]);
            // both of them in a folder that goes up whole
            upload_tree(&t.dir, &url).unwrap();
            assert_eq!(texts(), ["beside", "picked"]);
        });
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

    /// Names outside the system's code page, there and back, on the same server (it needs write rights: `-w`).
    #[test]
    fn live_server_names() {
        let Ok(base) = std::env::var("RF_FTP_TEST") else { return };
        let dir = std::env::temp_dir().join(format!("rf-ftp-远程-{}", std::process::id()));
        let tree = dir.join("文件夹 ğ");
        std::fs::create_dir_all(&tree).unwrap();
        let body: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(tree.join("远程é.bin"), &body).unwrap();
        std::fs::write(tree.join("empty 空.txt"), b"").unwrap();
        let names = |url: &str| list(url).unwrap().iter().map(|e| e.name.to_string()).collect::<std::collections::BTreeSet<_>>();
        let set = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<std::collections::BTreeSet<_>>();
        upload_tree(&tree, &base).expect("upload");
        let up = child_url(&base, "文件夹 ğ");
        assert!(names(&base).contains("文件夹 ğ"));
        assert_eq!(names(&up), set(&["远程é.bin", "empty 空.txt"]));
        rename(&child_url(&up, "远程é.bin"), "plain.bin").expect("rename to ASCII");
        rename(&child_url(&up, "plain.bin"), "改名.bin").expect("rename from ASCII");
        make_dir(&up, "新建").expect("make a folder");
        let back = dir.join("回来");
        std::fs::create_dir_all(&back).unwrap();
        let got = download_into(&up, true, &back).expect("download");
        assert_eq!(std::fs::read(got.join("改名.bin")).unwrap(), body);
        assert_eq!(std::fs::read(got.join("empty 空.txt")).unwrap(), b"");
        assert!(got.join("新建").is_dir());
        delete(&up, true).expect("delete");
        assert!(!names(&base).contains("文件夹 ğ"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
