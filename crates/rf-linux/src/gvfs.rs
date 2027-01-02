//! Network places on Linux through GVfs, the way GNOME's own file manager reaches them: `gio mount` connects a share
//! (`smb://server/share`, `dav://`, `nfs://`...), and GVfs shows it as an ordinary folder under `$XDG_RUNTIME_DIR/gvfs`, which
//! the rest of rustyfiles reads like any other. `sftp://` is not here: rustyfiles has its own SFTP (rf-win's sftp.rs, built for
//! Linux too), with the same questions about keys and passwords as on Windows.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The schemes GVfs mounts that an address may start with.
const SCHEMES: [&str; 5] = ["smb://", "dav://", "davs://", "nfs://", "afp://"];

/// Whether `text` is a network address to connect with GVfs (`smb://server/share`).
pub fn is_uri(text: &str) -> bool {
    let t = text.trim();
    // (asked of any text typed as an address: the cut may fall inside a letter such as "ğ")
    SCHEMES.iter().any(|s| t.len() > s.len() && t.get(..s.len()).is_some_and(|start| start.eq_ignore_ascii_case(s)))
}

/// The virtual SMB server root GIO lists without mounting (`smb://user@server/`).
pub fn server_root(path: &Path) -> Option<String> {
    let text = path.to_str()?.trim();
    let scheme = text.get(..6)?;
    if !scheme.eq_ignore_ascii_case("smb://") {
        return None;
    }
    let rest = &text[6..];
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() || !path.bytes().all(|b| b == b'/') || authority.chars().any(|c| matches!(c, '?' | '#' | '\\')) {
        return None;
    }
    Some(format!("smb://{authority}/"))
}

/// A selected server share as a URI path segment, preserving the root's user and domain.
pub fn share_uri(root: &str, name: &str) -> Option<String> {
    if server_root(Path::new(root)).is_none()
        || name.is_empty()
        || name == "."
        || name == ".."
        || name.chars().any(|c| matches!(c, '/' | '\\'))
    {
        return None;
    }
    Some(format!("{}/{}", root.trim_end_matches('/'), escape(name)))
}

/// `name` as one segment of an address.
fn escape(name: &str) -> String {
    name.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The address of a share or of a folder below one (`smb://me@nas/docs/2026`), the way it is kept in the settings (issue 6358):
/// a password written in it is dropped, and every name is encoded anew. `None` for anything else: a server alone, another
/// scheme, a name that is no single folder. The settings are a file anyone can write to, so what they hold comes through here too.
pub fn folder_address(text: &str) -> Option<String> {
    let text = text.trim();
    if !text.get(..6)?.eq_ignore_ascii_case("smb://") {
        return None;
    }
    let (authority, folders) = text[6..].split_once('/')?;
    let (user, server) = authority.rsplit_once('@').map_or((None, authority), |(u, s)| (Some(u), s));
    let (host, port) = match server.strip_prefix('[') {
        Some(v6) => {
            let (host, port) = v6.split_once(']')?;
            (host, if port.is_empty() { None } else { Some(port.strip_prefix(':')?) })
        }
        None => server.split_once(':').map_or((server, None), |(h, p)| (h, Some(p))),
    };
    let v6 = server.starts_with('[');
    let host_ok = !host.is_empty() && host.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '_') || (v6 && matches!(c, ':' | '%')));
    if !host_ok || port.is_some_and(|p| p.parse::<u16>().is_err()) {
        return None;
    }
    let mut out = "smb://".to_string();
    if let Some(user) = user {
        // (what follows the first colon is the password; a colon can also be written %3A)
        let user = decoded(user)?;
        let user = user.split(':').next().unwrap_or("");
        if !user.is_empty() {
            out.push_str(&user.split(';').map(escape).collect::<Vec<_>>().join(";"));
            out.push('@');
        }
    }
    out.push_str(server);
    let mut any = false;
    for folder in folders.split('/').filter(|f| !f.is_empty()) {
        let name = decoded(folder)?;
        if name == "." || name == ".." || name.contains(['/', '\\']) {
            return None;
        }
        out.push('/');
        out.push_str(&escape(&name));
        any = true;
    }
    any.then_some(out)
}

/// A part of an address with its `%xx` read; `None` when it holds a control character or is no text.
fn decoded(part: &str) -> Option<String> {
    Some(unescape(part)).filter(|s| !s.chars().any(|c| c.is_control() || c == '\u{FFFD}'))
}

/// The names in a [`folder_address`], the share first.
pub fn address_folders(address: &str) -> Vec<String> {
    let folders = address.get(6..).and_then(|r| r.split_once('/')).map_or("", |(_, f)| f);
    folders.split('/').filter(|f| !f.is_empty()).map(unescape).collect()
}

/// The share a [`folder_address`] is in, as an address of its own.
pub fn share_address(address: &str) -> String {
    address.splitn(5, '/').take(4).collect::<Vec<_>>().join("/")
}

/// Whether two [`folder_address`]es name the same folder: SMB takes no notice of capitals, and GVfs writes a share's name small.
pub fn same_address(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || address_folders(a).join("/").to_lowercase() == address_folders(b).join("/").to_lowercase() && authority(a).eq_ignore_ascii_case(authority(b))
}

fn authority(address: &str) -> &str {
    address.get(6..).unwrap_or("").split('/').next().unwrap_or("")
}

/// The [`folder_address`] of a folder in a connected share. From the path alone, so it is cheap enough for drawing.
pub fn address_of(p: &Path) -> Option<String> {
    match root().and_then(|r| address_under(&r, p)) {
        Some(address) => Some(address),
        None => folder_address(&crate::kio::address(p)?),
    }
}

/// [`address_of`] below the folder GVfs shows its mounts in. Pure.
fn address_under(root: &Path, p: &Path) -> Option<String> {
    let mut parts = p.strip_prefix(root).ok()?.iter();
    let fields = parts.next()?.to_str()?.strip_prefix("smb-share:")?;
    let field = |k: &str| fields.split(',').find_map(|kv| kv.split_once('=').filter(|(key, _)| *key == k).map(|(_, v)| unescape(v)));
    let mut address = "smb://".to_string();
    if let Some(user) = field("user") {
        if let Some(domain) = field("domain") {
            address.push_str(&format!("{};", escape(&domain)));
        }
        address.push_str(&format!("{}@", escape(&user)));
    }
    let server = field("server")?;
    address.push_str(&if server.contains(':') && !server.starts_with('[') { format!("[{server}]") } else { server });
    if let Some(port) = field("port") {
        address.push_str(&format!(":{port}"));
    }
    address.push_str(&format!("/{}", escape(&field("share")?)));
    for folder in parts {
        address.push_str(&format!("/{}", escape(folder.to_str()?)));
    }
    folder_address(&address)
}

/// Server share names returned by GIO; sorting and filtering match the Windows server-root view.
pub fn share_names(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = listing
        .lines()
        .map(str::trim)
        .map(|name| name.trim_end_matches('/'))
        .filter(|name| !name.is_empty() && !name.ends_with('$'))
        .map(str::to_owned)
        .collect();
    names.sort_by(|a, b| rf_core::sort::natural_cmp(a, b));
    names.dedup();
    names
}

/// Shares exposed by the virtual SMB server root; unlike a mounted share, the root itself has no FUSE path (issue 5396).
pub fn shares(root: &str, password: Option<&str>, limit: Duration) -> std::io::Result<Vec<String>> {
    let result = match password {
        Some(password) => list_with_password(root, password, limit),
        None => run_gio(&["list", root], limit).or_else(|_| {
            // (gio lists a server only once it is mounted. One mounted meanwhile, "already mounted" here, is listed all the same)
            let mounted = run_gio(&["mount", "-a", root], limit);
            run_gio(&["list", root], limit).map_err(|e| anyhow::anyhow!("{root}: {}", why_not(&mounted.err().unwrap_or(e), host_resolves(root))))
        }),
    }
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
    Ok(share_names(&result))
}

/// Mounts an SMB server root with `password` and lists it (`gio list` never asks for a login, it only fails); gio's terminal
/// questions are answered off the UI thread.
fn list_with_password(root: &str, password: &str, limit: Duration) -> anyhow::Result<String> {
    let mut child = Command::new("gio")
        .args(["mount", root])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { anyhow::anyhow!("{NO_GIO}") } else { anyhow::anyhow!("gio: {e}") })?;
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else { anyhow::bail!("gio: no pipes") };
    let stderr = child.stderr.take().map(drain);
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let stop = |child: &mut Child, why: &str| {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::anyhow!("{root}: {why}")
    };
    let began = Instant::now();
    let mut printed = String::new();
    let mut passwords = 0;
    loop {
        if began.elapsed() > limit {
            return Err(stop(&mut child, "the server did not answer in time"));
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => printed.push_str(&String::from_utf8_lossy(&chunk)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let Some(q) = question(&printed) else { continue };
        let answer = match &q {
            Question::User | Question::Domain => String::new(),
            Question::Password if passwords == 0 => password.to_string(),
            Question::Password => return Err(stop(&mut child, WRONG_LOGIN)),
            Question::Other(line) => return Err(stop(&mut child, &format!("gio asked what rustyfiles cannot answer yet: {line}"))),
        };
        passwords += usize::from(q == Question::Password);
        printed.clear();
        if writeln!(stdin, "{answer}").is_err() {
            break;
        }
    }
    drop(stdin);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if began.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => return Err(stop(&mut child, "the server did not answer in time")),
            Err(e) => return Err(stop(&mut child, &e.to_string())),
        }
    };
    let err = stderr.map(|t| String::from_utf8_lossy(&t.join().unwrap_or_default()).into_owned()).unwrap_or_default();
    // (listed whatever the mount said: a server that is already mounted fails to mount)
    if let Ok(listing) = run_gio(&["list", root], limit) {
        return Ok(listing);
    }
    // (gio ends well when its questions run out, even with nothing mounted)
    if status.success() {
        anyhow::bail!("{root}: {WRONG_LOGIN}");
    }
    let reason = err.trim().rsplit(": ").next().unwrap_or("").trim();
    anyhow::bail!("{root}: {}", if reason.is_empty() { "could not connect" } else { reason })
}

/// Where GVfs shows its mounts (`/run/user/1000/gvfs`).
fn root() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()).map(|d| PathBuf::from(d).join("gvfs"))
}

/// Connects `uri` (asking for nothing: a guest or a saved login) and returns the folder it is seen at; for a
/// server (`smb://nas`), its address, which [`shares`] lists. Waits at most `limit`; run it off the UI thread.
pub fn mount(uri: &str, limit: Duration) -> anyhow::Result<PathBuf> {
    let uri = uri.trim();
    anyhow::ensure!(is_uri(uri), "not a network address: {uri}");
    // (on KDE, KIO first: its own logins and password window)
    if let Some(p) = crate::kio::mount(uri)? {
        return Ok(p);
    }
    // (a server has no folder of its own in GVfs, and mounting it again fails with "already mounted": its shares are listed
    // instead, from the address itself, issue 5396)
    if let Some(root) = server_root(Path::new(uri)) {
        return Ok(root.into());
    }
    if let Some(p) = local_path(uri, limit) {
        return Ok(p);
    }
    // `-a`: as a guest when the server lets one in; stdin closed, so a share that wants a password fails instead of
    // waiting for one typed on a terminal nobody sees. The second try, without `-a`, mounts with a login the keyring has.
    let mut guest = String::new();
    for args in [vec!["mount", "-a", uri], vec!["mount", uri]] {
        match run_gio(&args, limit) {
            Ok(_) => {
                if let Some(p) = local_path(uri, limit) {
                    return Ok(p);
                }
            }
            Err(e) if guest.is_empty() => guest = e,
            Err(_) => {}
        }
    }
    // (an address below a share mounts the share: `gio info` then finds the folder in it)
    if let Some(p) = local_path(uri, limit) {
        return Ok(p);
    }
    anyhow::bail!("{uri}: {}", why_not(&guest, host_resolves(uri)))
}

/// Connects the share of a [`folder_address`] and returns the folder itself. The share is mounted and the folder looked for in it,
/// not mounted by its own address: GVfs answers a missing folder there as it does a missing share, and with "already mounted" once
/// the share is connected (issue 6358). Run it off the UI thread.
pub fn open_folder(address: &str, login: Option<(&str, &str)>, limit: Duration) -> anyhow::Result<PathBuf> {
    let share = share_address(address);
    let mut dir = match login {
        Some((user, password)) => mount_with_login(&share, user, password, limit)?,
        None => mount(&share, limit)?,
    };
    dir.extend(address_folders(address).into_iter().skip(1));
    match crate::kio::first_read(dir.clone()) {
        Ok(()) => Ok(dir),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => anyhow::bail!("{address}: {NO_FOLDER}"),
        Err(e) => anyhow::bail!("{address}: {e}"),
    }
}

/// Why a mount failed, from the guest try's error. Only that try says why: without `-a`, GVfs's SMB asks for a login
/// before it even looks for the server, so its question came for a server that does not exist too. `resolves`: whether
/// the address's server name is known (`None`: not checked).
fn why_not(guest: &str, resolves: Option<bool>) -> String {
    if resolves == Some(false) {
        return "server name not resolved".to_string();
    }
    if guest == NO_GIO {
        return NO_GIO.to_string();
    }
    if guest == ASKS_LOGIN || guest.to_ascii_lowercase().contains("denied") {
        return ASKS_LOGIN.to_string();
    }
    let reason = guest.rsplit(": ").next().unwrap_or("").trim();
    if reason.is_empty() { "could not connect".to_string() } else { reason.to_string() }
}

/// Whether the server name of `uri` resolves (`smb://nas/docs`: "nas"). `None` when the address names no server.
fn host_resolves(uri: &str) -> Option<bool> {
    use std::net::ToSocketAddrs;
    let rest = uri.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split_once(']')?.0,
        None => host_port.split(':').next()?,
    };
    if host.is_empty() {
        return None;
    }
    Some((host, 0).to_socket_addrs().map(|mut a| a.next().is_some()).unwrap_or(false))
}

/// What a failed mount says when GVfs's `gio` is not installed (a desktop without GVfs, such as KDE without it).
const NO_GIO: &str = "GVfs is not installed (the gio command was not found)";

/// What a failed mount says when the place wants a user name and password: the app then asks for the password
/// ([`wants_login`], [`mount_with_password`]).
pub(crate) const ASKS_LOGIN: &str = "the server asks for a user name and password";

/// What [`mount_with_password`] says when the server refused the login.
pub(crate) const WRONG_LOGIN: &str = "the user name or password was not accepted";

/// What [`open_folder`] says when the share is there and the folder is not.
const NO_FOLDER: &str = "the folder is not in the share";

/// What kept a network place from opening, as far as the person can do something about it.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Trouble {
    /// No server has that name.
    Name,
    /// The server is off, out of reach, or shares nothing.
    NoAnswer,
    /// The server has no such share.
    NoShare,
    /// The share is connected, the folder in it is gone.
    NoFolder,
    /// GVfs is not installed.
    NoGvfs,
    /// Another reason, told by the error alone.
    Other,
}

/// The kind of a failed [`mount`]'s or [`shares`]'s error, from its text. Pure. (GVfs may say it in the desktop's language: then
/// it is `Other`.)
pub fn trouble(error: &str) -> Trouble {
    const NO_ANSWER: [&str; 7] =
        ["Connection refused", "No route to host", "Host is down", "Network is unreachable", "timed out", "did not answer in time", "Connection reset by peer"];
    if error.ends_with("server name not resolved") {
        Trouble::Name
    } else if error.ends_with(NO_GIO) {
        Trouble::NoGvfs
    } else if error.ends_with(NO_FOLDER) {
        Trouble::NoFolder
    } else if NO_ANSWER.iter().any(|s| error.ends_with(s)) {
        Trouble::NoAnswer
    } else if error.ends_with("No such file or directory") {
        Trouble::NoShare
    } else {
        Trouble::Other
    }
}

/// Whether a failed [`mount`] or [`mount_with_password`] wants a password (asked again after a refused one).
pub fn wants_login(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    s.ends_with(ASKS_LOGIN) || s.ends_with(WRONG_LOGIN)
}

/// Whether an SMB share-listing error is asking for or rejecting a login.
pub fn wants_share_login(s: &str) -> bool {
    s.contains(ASKS_LOGIN) || s.contains(WRONG_LOGIN)
}

/// Whether an SMB share-listing login was refused.
pub fn share_login_refused(s: &str) -> bool {
    s.contains(WRONG_LOGIN)
}

/// Whether a failed [`mount_with_password`] was refused for its login.
pub fn login_refused(e: &anyhow::Error) -> bool {
    e.to_string().ends_with(WRONG_LOGIN)
}

/// Who the password is asked for: `me@nas`, the address's user or the login's name, which is the one GVfs signs in as.
pub fn login_target(uri: &str) -> String {
    let authority = uri.split_once("://").map_or("", |(_, r)| r).split('/').next().unwrap_or("");
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, h)) => (u.to_string(), h),
        None => (std::env::var("USER").unwrap_or_default(), authority),
    };
    let host = host_port.strip_prefix('[').and_then(|v6| v6.split_once(']')).map_or_else(|| host_port.split(':').next().unwrap_or(""), |(h, _)| h);
    if user.is_empty() { host.to_string() } else { format!("{user}@{host}") }
}

/// Connects `uri` as `user` with `password`: through KIO on KDE, else GVfs. A user written in the address is the one used.
/// With no user at all (`""`: a password this login's shares were listed with) GVfs signs in as it did then.
pub fn mount_with_login(uri: &str, user: &str, password: &str, limit: Duration) -> anyhow::Result<PathBuf> {
    let uri = uri.trim();
    let named = crate::kio::user_of(uri);
    let user = named.as_deref().unwrap_or(user);
    if !user.is_empty() && crate::kio::applies(uri) {
        return crate::kio::mount_with_login(uri, user, password);
    }
    match named {
        Some(_) => mount_with_password(uri, password, limit),
        None => mount_with_password(&with_user(uri, user), password, limit),
    }
}

/// `uri` with the typed user name in it, written so that no character of the name (`/`, `#`, `@`) can end the user part:
/// `DOMAIN/me` would else connect to a computer named DOMAIN, and give it the password.
fn with_user(uri: &str, user: &str) -> String {
    match uri.split_once("://") {
        Some((scheme, rest)) if !user.is_empty() => format!("{scheme}://{}@{rest}", crate::kio::encode(user)),
        _ => uri.to_string(),
    }
}

/// Connects `uri` signed in with `password`, as the address's user (`smb://me@nas/docs`; `DOMAIN;me@` for a domain) or the
/// login's name, and returns the folder it is seen at. gio asks on its terminal; here its questions are answered as they come:
/// the user and the domain with their defaults, the password with `password`. Asked for the password a second time, the
/// server refused it: gio is stopped and [`login_refused`] says so. Waits at most `limit`; run it off the UI thread.
pub fn mount_with_password(uri: &str, password: &str, limit: Duration) -> anyhow::Result<PathBuf> {
    let uri = uri.trim();
    anyhow::ensure!(is_uri(uri), "not a network address: {uri}");
    if let Some(p) = local_path(uri, limit) {
        return Ok(p);
    }
    let mut child = Command::new("gio")
        .args(["mount", uri])
        // (the questions in English, as `question` reads them)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { anyhow::anyhow!("{uri}: {NO_GIO}") } else { anyhow::anyhow!("gio: {e}") })?;
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else { anyhow::bail!("gio: no pipes") };
    let stderr = child.stderr.take().map(drain);
    // (gio's output on a thread of its own: a read waits, and the limit must not)
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let stop = |child: &mut Child, why: &str| {
        let _ = child.kill();
        let _ = child.wait();
        anyhow::anyhow!("{uri}: {why}")
    };
    let began = Instant::now();
    let mut printed = String::new();
    let mut passwords = 0;
    loop {
        if began.elapsed() > limit {
            return Err(stop(&mut child, "the server did not answer in time"));
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => printed.push_str(&String::from_utf8_lossy(&chunk)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            // (gio closed its output: it has ended)
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let Some(q) = question(&printed) else { continue };
        let answer = match &q {
            Question::User | Question::Domain => String::new(),
            Question::Password if passwords == 0 => password.to_string(),
            Question::Password => return Err(stop(&mut child, WRONG_LOGIN)),
            Question::Other(line) => return Err(stop(&mut child, &format!("gio asked what rustyfiles cannot answer yet: {line}"))),
        };
        passwords += usize::from(q == Question::Password);
        printed.clear();
        if writeln!(stdin, "{answer}").is_err() {
            break;
        }
    }
    drop(stdin);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if began.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => return Err(stop(&mut child, "the server did not answer in time")),
            Err(e) => return Err(stop(&mut child, &e.to_string())),
        }
    };
    let err = stderr.map(|t| String::from_utf8_lossy(&t.join().unwrap_or_default()).into_owned()).unwrap_or_default();
    if status.success()
        && let Some(p) = local_path(uri, limit)
    {
        return Ok(p);
    }
    let reason = err.trim().rsplit(": ").next().unwrap_or("").trim();
    anyhow::bail!("{uri}: {}", if reason.is_empty() { "could not connect" } else { reason })
}

/// One of gio's questions on its terminal.
#[derive(Debug, PartialEq, Eq)]
enum Question {
    User,
    Domain,
    Password,
    /// One this does not answer (a choice, such as whether to trust a server).
    Other(String),
}

/// The question at the end of what gio printed, once it is whole: gio ends one with ": " and waits (`User [me]: `,
/// `Domain [WORKGROUP]: `, `Password: `). Pure.
fn question(printed: &str) -> Option<Question> {
    if !printed.ends_with(": ") {
        return None;
    }
    let line = printed.trim_end().rsplit('\n').next().unwrap_or("").trim();
    Some(if line.starts_with("User") {
        Question::User
    } else if line.starts_with("Domain") {
        Question::Domain
    } else if line.starts_with("Password") {
        Question::Password
    } else {
        Question::Other(line.to_string())
    })
}

/// Disconnects the network place GVfs shows at `dir` (a folder [`mounts`] gave): `gio mount -u` takes the place's address,
/// not its folder, so the address is found among the mounted ones by the folder each is seen at.
pub fn unmount(dir: &Path, limit: Duration) -> anyhow::Result<()> {
    let list = run_gio(&["mount", "-l"], limit).map_err(|e| anyhow::anyhow!("gio: {e}"))?;
    let uri = list
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Mount(").and_then(|r| r.split_once(" -> ")).map(|(_, u)| u.trim()))
        .find(|u| local_path(u, limit).as_deref() == Some(dir))
        .ok_or_else(|| anyhow::anyhow!("{}: not a connected network place", dir.display()))?
        .to_string();
    run_gio(&["mount", "-u", &uri], limit).map(|_| ()).map_err(|e| anyhow::anyhow!("{uri}: {e}"))
}

/// The readable name of a GVfs mount folder ("docs on nas"), for the breadcrumb and the tab title; `None` for any other path.
/// From the path alone, so it is cheap enough for drawing.
pub fn mount_label(p: &Path) -> Option<String> {
    let root = root()?;
    let name = p.file_name()?;
    (p.parent()? == root).then(|| mount_name(&name.to_string_lossy()))
}

/// The local folder of a mounted address (`gio info`'s "local path"), or `None` when it is not mounted.
fn local_path(uri: &str, limit: Duration) -> Option<PathBuf> {
    let out = run_gio(&["info", "-a", "standard::name", uri], limit).ok()?;
    out.lines().find_map(|l| l.trim().strip_prefix("local path: ")).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// `gio` with `args`, answering in English whatever language the desktop is in: its "local path" is "Lokaler Pfad" on a German one,
/// and no network place opened there. (UTF-8, or a folder's "ü" would be a "?". `LANGUAGE` goes too: some systems ask it first.)
fn gio(args: &[&str]) -> Command {
    let mut gio = Command::new("gio");
    gio.args(args).env("LC_ALL", "C.UTF-8").env_remove("LANGUAGE");
    gio
}

/// Reads a pipe to its end on a thread of its own, so a gio that prints more than the pipe
/// holds is never left blocked writing while this side waits for it to end.
fn drain<T: Read + Send + 'static>(mut pipe: T) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = pipe.read_to_end(&mut out);
        out
    })
}

/// Runs `gio` with `args`, stdin closed, and returns its output; its error text when it fails or takes over `limit`.
fn run_gio(args: &[&str], limit: Duration) -> Result<String, String> {
    let mut child = gio(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        // (said whole by why_not: its "No such file or directory" would read as a missing share)
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { NO_GIO.to_string() } else { format!("gio: {e}") })?;
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let text = stdout.map(|t| String::from_utf8_lossy(&t.join().unwrap_or_default()).into_owned()).unwrap_or_default();
                if status.success() {
                    return Ok(text);
                }
                let err = stderr.map(|t| String::from_utf8_lossy(&t.join().unwrap_or_default()).trim().to_string()).unwrap_or_default();
                // (asked for a login, gio prints the question on stdout and says nothing on stderr)
                return Err(if text.contains("Authentication Required") { ASKS_LOGIN.to_string() } else { err });
            }
            Ok(None) if began.elapsed() < limit => std::thread::sleep(Duration::from_millis(2)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the server did not answer in time".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// The network places GVfs has mounted, by name ("docs on server"), each with its folder.
pub fn mounts() -> Vec<(String, PathBuf)> {
    let Some(root) = root() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(&root) else { return Vec::new() };
    let mut out: Vec<(String, PathBuf)> = rd.flatten().map(|e| (mount_name(&e.file_name().to_string_lossy()), e.path())).collect();
    out.sort_by(|a, b| rf_core::sort::natural_cmp(&a.0, &b.0));
    out
}

/// A readable name for a GVfs mount folder: `smb-share:server=nas,share=docs` is "docs on nas", `sftp:host=box,user=me`
/// "me on box". Pure.
pub(crate) fn mount_name(folder: &str) -> String {
    let Some((kind, rest)) = folder.split_once(':') else { return folder.to_string() };
    let field = |k: &str| rest.split(',').find_map(|kv| kv.split_once('=').filter(|(key, _)| *key == k).map(|(_, v)| unescape(v)));
    let host = field("server").or_else(|| field("host"));
    let what = field("share").or_else(|| field("user")).or_else(|| field("prefix").map(|p| p.trim_matches('/').to_string()).filter(|p| !p.is_empty()));
    match (what, host) {
        (Some(w), Some(h)) => format!("{w} on {h}"),
        (None, Some(h)) => h,
        _ => kind.to_string(),
    }
}

/// GVfs writes characters a key cannot hold as `%xx`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `p` is inside a GVfs mount (a network folder: slower, and not watched).
pub fn is_mounted_path(p: &Path) -> bool {
    root().is_some_and(|r| p.starts_with(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_addresses_are_told_apart() {
        assert!(is_uri("smb://nas/docs"));
        assert!(is_uri(" SMB://Nas/Docs "));
        assert!(!is_uri("sftp://me@box/home"), "SFTP is rustyfiles' own");
        assert!(!is_uri("smb://"), "a scheme alone is no place");
        assert!(!is_uri("/home/me"));
        assert!(!is_uri("https://example.com"));
        assert!(!is_uri("ftp://host/"), "FTP is rustyfiles' own");
    }

    #[test]
    fn any_text_can_be_asked_about() {
        for text in ["dosyağım", "belgeğler", "文档文档", "ağ", "s😀😀"] {
            assert!(!is_uri(text), "{text}");
        }
    }

    #[test]
    fn smb_server_roots_preserve_the_authenticated_authority() {
        assert_eq!(server_root(Path::new("smb://DOMAIN;user@nas/")), Some("smb://DOMAIN;user@nas/".into()));
        assert_eq!(server_root(Path::new("SMB://user@nas")), Some("smb://user@nas/".into()));
        assert_eq!(server_root(Path::new("smb://nas/share")), None);
        assert_eq!(server_root(Path::new("smb://nas/?query")), None);
        assert_eq!(server_root(Path::new("dav://nas/")), None);
    }

    #[test]
    fn server_share_names_and_uris_are_safe_and_sorted() {
        assert_eq!(
            share_names("Public/\nFolder 2/\nFolder 10/\nIPC$/\n\n"),
            vec!["Folder 2".to_string(), "Folder 10".to_string(), "Public".to_string()]
        );
        assert_eq!(share_uri("smb://DOMAIN;user@nas/", "Team files"), Some("smb://DOMAIN;user@nas/Team%20files".into()));
        assert_eq!(share_uri("smb://nas/", "Finance#1"), Some("smb://nas/Finance%231".into()));
        assert_eq!(share_uri("smb://nas/", "../share"), None);
        assert_eq!(share_uri("dav://nas/", "share"), None);
        assert!(wants_share_login(ASKS_LOGIN));
        assert!(wants_share_login(WRONG_LOGIN));
        assert!(share_login_refused(WRONG_LOGIN));
        assert!(!share_login_refused("could not connect"));
    }

    #[test]
    fn a_kept_address_is_whole_and_has_no_password() {
        let kept = |t: &str| folder_address(t);
        assert_eq!(kept(" SMB://nas/Team files/2026/ção#1/ "), Some("smb://nas/Team%20files/2026/%C3%A7%C3%A3o%231".into()));
        assert_eq!(kept("smb://nas/a%20b/100%25/x%3Fy"), Some("smb://nas/a%20b/100%25/x%3Fy".into()), "encoded once, not twice");
        assert_eq!(kept("smb://nas/docs/100%"), Some("smb://nas/docs/100%25".into()));
        assert_eq!(kept("smb://ana:secret@nas:1445/docs"), Some("smb://ana@nas:1445/docs".into()));
        assert_eq!(kept("smb://DOM;ana:s@cret@nas/docs"), Some("smb://DOM;ana@nas/docs".into()));
        assert_eq!(kept("smb://ana%3Asecret@nas/docs"), Some("smb://ana@nas/docs".into()));
        assert_eq!(kept("smb://:secret@nas/docs"), Some("smb://nas/docs".into()));
        assert_eq!(kept("smb://ana@[::1]:445/docs"), Some("smb://ana@[::1]:445/docs".into()));
        for bad in ["", "smb://", "smb://nas", "smb://nas/", "smb:///docs", "dav://nas/docs", "file:///etc", "/home/ção", "ção://x/y", "smb://nas:x/docs", "smb://ana:a/b@nas/docs"] {
            assert_eq!(kept(bad), None, "{bad}");
        }
        for bad in ["smb://nas/docs/../x", "smb://nas/docs/%2E%2E/x", "smb://nas/docs/a%2Fb", "smb://nas/docs/a\\b", "smb://nas/docs/a%0Ab", "smb://nas/docs/%FF", "smb://n as/docs", "smb://nas?x/docs"] {
            assert_eq!(kept(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_folder_in_a_connected_share_has_an_address() {
        let root = Path::new("/run/user/1/gvfs");
        let of = |p: &str| address_under(root, &root.join(p));
        // (the folder names as gvfsd-fuse wrote them)
        assert_eq!(
            of("smb-share:port=1445,server=127.0.0.1,share=team%20files,user=ana/Projetos 2026/Relatórios ção"),
            Some("smb://ana@127.0.0.1:1445/team%20files/Projetos%202026/Relat%C3%B3rios%20%C3%A7%C3%A3o".into())
        );
        assert_eq!(of("smb-share:server=nas,share=docs/100% #1"), Some("smb://nas/docs/100%25%20%231".into()));
        assert_eq!(of("smb-share:domain=DOM,server=nas,share=docs,user=ana"), Some("smb://DOM;ana@nas/docs".into()));
        assert_eq!(of("smb-share:server=::1,share=docs"), Some("smb://[::1]/docs".into()));
        assert_eq!(of("dav:host=nas,ssl=true/x"), None);
        assert_eq!(of(""), None);
        assert_eq!(address_under(root, Path::new("/home/ção")), None);
    }

    #[test]
    fn a_kept_address_is_taken_apart() {
        let a = "smb://ana@nas:1445/Team%20files/100%25/%C3%81";
        assert_eq!(share_address(a), "smb://ana@nas:1445/Team%20files");
        assert_eq!(share_address("smb://nas/docs"), "smb://nas/docs");
        assert_eq!(address_folders(a), ["Team files", "100%", "Á"]);
        assert!(same_address(a, "smb://ana@NAS:1445/team%20files/100%25/%C3%A1"));
        assert!(!same_address(a, "smb://nas:1445/Team%20files/100%25/%C3%81"), "another login is another mount");
        assert!(!same_address(a, &share_address(a)));
        assert_eq!(trouble(&format!("{a}: {NO_FOLDER}")), Trouble::NoFolder);
    }

    #[test]
    fn a_failure_is_told_by_its_cause() {
        // gio's own texts, as why_not leaves them
        let why = |guest: &str, resolves| format!("smb://nas/docs: {}", why_not(guest, resolves));
        assert_eq!(trouble(&why("gio: smb://nas/docs/: Failed to mount Windows share: Connection refused", Some(true))), Trouble::NoAnswer);
        assert_eq!(trouble(&why("the server did not answer in time", None)), Trouble::NoAnswer);
        assert_eq!(trouble(&why("gio: smb://nas/docs/: Failed to mount Windows share: Connection refused", Some(false))), Trouble::Name);
        assert_eq!(trouble(&why("gio: smb://nas/docs/: Failed to mount Windows share: No such file or directory", Some(true))), Trouble::NoShare);
        assert_eq!(trouble(&why(NO_GIO, None)), Trouble::NoGvfs);
        assert_eq!(trouble(&why("gio: smb://nas/: Location is already mounted", None)), Trouble::Other);
    }

    #[test]
    fn mount_folders_get_readable_names() {
        assert_eq!(mount_name("smb-share:server=127.0.0.1,share=rftest"), "rftest on 127.0.0.1");
        assert_eq!(mount_name("sftp:host=box.local,user=me"), "me on box.local");
        assert_eq!(mount_name("dav:host=cloud,ssl=true,prefix=%2Fremote.php%2Fwebdav"), "remote.php/webdav on cloud");
        assert_eq!(mount_name("smb-share:server=nas,share=my%20files"), "my files on nas");
        assert_eq!(mount_name("odd"), "odd");
    }

    #[test]
    fn a_failed_mount_says_why_from_the_guest_try() {
        // (what gio said for each, tried against Samba: SMB asks for a login without -a even when there is no server)
        assert_eq!(why_not("gio: smb://h/priv/: Anonymous access denied", Some(true)), ASKS_LOGIN);
        assert_eq!(why_not(ASKS_LOGIN, Some(true)), ASKS_LOGIN);
        assert_eq!(why_not("gio: smb://h/nosuch/: Failed to mount Windows share: No such file or directory", Some(true)), "No such file or directory");
        assert_eq!(why_not("gio: smb://h:1446/pub/: Failed to mount Windows share: Connection refused", Some(true)), "Connection refused");
        assert_eq!(why_not("gio: smb://nohost.invalid/x/: Failed to mount Windows share: Invalid argument", Some(false)), "server name not resolved");
        assert_eq!(why_not("", None), "could not connect");
        assert_eq!(why_not(NO_GIO, Some(true)), NO_GIO, "not the 'No such file or directory' of a missing share");
    }

    #[test]
    fn gio_answers_in_english_on_a_desktop_in_another_language() {
        let gio = gio(&["info", "smb://nas/docs"]);
        let set: Vec<_> = gio.get_envs().map(|(k, v)| (k.to_str().unwrap(), v.map(|v| v.to_str().unwrap()))).collect();
        assert_eq!(set, [("LANGUAGE", None), ("LC_ALL", Some("C.UTF-8"))]);
    }

    #[test]
    fn the_server_name_is_read_from_the_address() {
        assert_eq!(host_resolves("smb://localhost/docs"), Some(true));
        assert_eq!(host_resolves("sftp://me@localhost:2222/home"), Some(true));
        assert_eq!(host_resolves("smb://nohost.invalid/x"), Some(false));
        assert_eq!(host_resolves("smb:///x"), None);
    }

    #[test]
    fn gio_questions_are_read_once_whole() {
        assert_eq!(question("Authentication Required\nEnter user and password for share \u{201c}docs\u{201d} on \u{201c}nas\u{201d}:\nUser [me]: "), Some(Question::User));
        assert_eq!(question("Domain [WORKGROUP]: "), Some(Question::Domain));
        assert_eq!(question("Password: "), Some(Question::Password));
        assert_eq!(question("Authentication Required\nUser [m"), None, "not whole yet");
        assert_eq!(question("Pass"), None);
        assert_eq!(question("Choice [0]: "), Some(Question::Other("Choice [0]:".into())));
    }

    #[test]
    fn the_password_is_asked_for_the_user_gvfs_signs_in_as() {
        assert_eq!(login_target("smb://me@nas/docs"), "me@nas");
        assert_eq!(login_target("smb://me@nas:1445/docs"), "me@nas");
        assert_eq!(login_target("smb://DOM;me@[::1]:445/x"), "DOM;me@::1");
        let user = std::env::var("USER").unwrap_or_default();
        assert_eq!(login_target("smb://nas/docs"), if user.is_empty() { "nas".to_string() } else { format!("{user}@nas") });
    }

    #[test]
    fn a_typed_user_name_cannot_change_the_server() {
        assert_eq!(with_user("smb://nas/docs", "me"), "smb://me@nas/docs");
        assert_eq!(with_user("smb://nas", "DOM;me"), "smb://DOM;me@nas");
        assert_eq!(with_user("smb://nas/docs", "DOMAIN/me"), "smb://DOMAIN%2Fme@nas/docs");
        assert_eq!(with_user("smb://nas", "host#1"), "smb://host%231@nas");
        assert_eq!(with_user("smb://nas", "a@b%6F?"), "smb://a%40b%256F%3F@nas");
        assert_eq!(with_user("smb://nas", "DOM\\me"), "smb://DOM%5Cme@nas");
        assert_eq!(with_user("smb://nas", ""), "smb://nas");
    }

    #[test]
    fn only_a_mount_folder_has_a_place_name() {
        let Some(root) = root() else { return };
        assert_eq!(mount_label(&root.join("smb-share:server=nas,share=docs")).as_deref(), Some("docs on nas"));
        assert_eq!(mount_label(&root.join("smb-share:server=nas,share=docs").join("sub")), None);
        assert_eq!(mount_label(&root), None);
        assert_eq!(mount_label(Path::new("/home")), None);
    }

    #[test]
    fn a_missing_gio_or_address_fails_instead_of_waiting() {
        assert!(mount("/not/a/uri", Duration::from_millis(100)).is_err());
    }
}
