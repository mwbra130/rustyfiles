//! LocalSend protocol v2, send and receive, started by `lib.rs` only when `Config::localsend` is set.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme, StreamOwned};
use serde::Deserialize;
use serde_json::{json, Map, Value};

pub(crate) struct LsConfig {
    pub alias: String,
    pub device_model: String,
    pub device_type: String,
    pub state_dir: String,
    pub inbox: String,
    pub port: u16,
    pub discovery: bool,
    pub pin: String,
    pub local_only: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct LsPeer {
    pub fingerprint: String,
    pub alias: String,
    pub device_model: Option<String>,
    pub device_type: Option<String>,
    pub ip: String,
    pub port: u16,
    pub protocol: String,
}

#[derive(Debug, Clone)]
pub(crate) struct LsOffer {
    pub id: u64,
    pub transfer: u64,
    pub from_fingerprint: String,
    pub from_name: String,
    pub from_os: String,
    pub names: Vec<String>,
    pub file_count: u64,
    pub total_bytes: u64,
    pub text: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct LsResult {
    pub ok: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub paths: Vec<String>,
}

pub(crate) trait LsListener: Send + Sync {
    fn peers_changed(&self, peers: Vec<LsPeer>);
    fn offer(&self, offer: LsOffer);
    fn progress(&self, transfer: u64, done: u64, total: u64);
    fn finished(&self, transfer: u64, result: LsResult);
    fn text_received(&self, from_fingerprint: String, from_name: String, text: String);
}

pub(crate) struct Engine {
    inner: Arc<Inner>,
}

const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
const MULTICAST_PORT: u16 = 53317;
pub(crate) const ID_OFFSET: u64 = 1 << 62;
const PREPARE_CAP: u64 = 16 * 1024 * 1024;
const PREVIEW_CAP: usize = 1024 * 1024;
const SMALL_BODY_CAP: u64 = 64 * 1024;
const RESPONSE_CAP: u64 = 1024 * 1024;
const DRAIN_CAP: u64 = 16 * 1024 * 1024;
const HEADER_CAP: usize = 64 * 1024;
const CHUNK: usize = 64 * 1024;
const ANNOUNCE_BURST_MS: [u64; 4] = [0, 100, 500, 2000];

fn peer_key(fingerprint: &str) -> String {
    fingerprint.trim().to_ascii_lowercase()
}

fn own_address(ip: &str) -> bool {
    let Ok(addr) = ip.trim().split('%').next().unwrap_or_default().parse::<IpAddr>() else {
        return false;
    };
    if addr.is_loopback() || addr.is_unspecified() {
        return true;
    }
    let bind: SocketAddr = if addr.is_ipv6() { (std::net::Ipv6Addr::UNSPECIFIED, 0).into() } else { (Ipv4Addr::UNSPECIFIED, 0).into() };
    let Ok(socket) = UdpSocket::bind(bind) else {
        return false;
    };
    socket.connect((addr, 9)).is_ok() && socket.local_addr().is_ok_and(|local| local.ip() == addr)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, data);
    hex_lower(digest.as_ref())
}

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

fn random_bytes(count: usize) -> Vec<u8> {
    let mut buf = vec![0u8; count];
    if SystemRandom::new().fill(&mut buf).is_ok() {
        return buf;
    }
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let seed = format!("{}-{}-{}", std::process::id(), nanos, FALLBACK_COUNTER.fetch_add(1, Ordering::SeqCst));
        out.extend_from_slice(ring::digest::digest(&ring::digest::SHA256, seed.as_bytes()).as_ref());
    }
    out.truncate(count);
    out
}

fn random_hex(count: usize) -> String {
    hex_lower(&random_bytes(count))
}

fn uuid_string() -> String {
    let bytes = random_bytes(16);
    let hex = hex_lower(&bytes);
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(|ch| ch == '/' || ch == '\\').next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|ch| ch == ' ' || ch == '.');
    let mut result: String = trimmed.chars().take(180).collect();
    result = result.trim_matches(|ch| ch == ' ' || ch == '.').to_string();
    if result.is_empty() {
        return "file".to_string();
    }
    let stem = result.split('.').next().unwrap_or("").to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9") {
        result = format!("_{result}");
    }
    result
}

/// A received file name as a safe relative path that cannot leave the destination.
fn sanitize_rel_path(name: &str) -> String {
    let parts: Vec<String> = name
        .split(|ch| ch == '/' || ch == '\\')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .map(sanitize_file_name)
        .collect();
    if parts.is_empty() { "file".to_string() } else { parts.join("/") }
}

fn symlink_below(base: &Path, dir: &Path) -> bool {
    let Ok(rel) = dir.strip_prefix(base) else {
        return true;
    };
    let mut current = base.to_path_buf();
    for part in rel.components() {
        current.push(part);
        if std::fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

fn dedupe_dest(dir: &Path, rel: &str, reserved: &HashSet<PathBuf>) -> PathBuf {
    let candidate = dir.join(rel);
    if !reserved.contains(&candidate) && !candidate.exists() {
        return candidate;
    }
    let parent = candidate.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| dir.to_path_buf());
    let name = candidate.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_string());
    let (stem, ext) = match name.rfind('.') {
        Some(index) if index > 0 => (name[..index].to_string(), name[index..].to_string()),
        _ => (name, String::new()),
    };
    for number in 1..10000 {
        let candidate = parent.join(format!("{stem} ({number}){ext}"));
        if !reserved.contains(&candidate) && !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem} ({}){ext}", random_hex(4)))
}

fn mime_for_name(name: &str) -> String {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mime = match ext.as_str() {
        "txt" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "json" => "application/json",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "apk" => "application/vnd.android.package-archive",
        _ => "application/octet-stream",
    };
    mime.to_string()
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        if bytes[index] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[index]);
        }
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn info_value(alias: &str, device_model: &str, device_type: &str, fingerprint: &str, port: u16, announce: Option<bool>) -> Value {
    let mut value = json!({
        "alias": alias,
        "version": "2.0",
        "deviceModel": device_model,
        "deviceType": device_type,
        "fingerprint": fingerprint.to_ascii_uppercase(),
        "port": port,
        "protocol": "https",
        "download": false
    });
    if let Some(announce) = announce {
        if let Some(object) = value.as_object_mut() {
            object.insert("announce".to_string(), json!(announce));
        }
    }
    value
}

enum OutSource {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

struct OutgoingFile {
    id: String,
    name: String,
    size: u64,
    file_type: String,
    sha256: Option<String>,
    preview: Option<String>,
    source: OutSource,
}

fn prepare_value(info: Value, files: &[OutgoingFile]) -> Value {
    let mut map = Map::new();
    for file in files {
        map.insert(
            file.id.clone(),
            json!({
                "id": file.id,
                "fileName": file.name,
                "size": file.size,
                "fileType": file.file_type,
                "sha256": file.sha256,
                "preview": file.preview,
                "metadata": null
            }),
        );
    }
    json!({
        "info": info,
        "files": Value::Object(map)
    })
}

#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InfoIn {
    alias: Option<String>,
    version: Option<String>,
    device_model: Option<String>,
    device_type: Option<String>,
    fingerprint: Option<String>,
    port: Option<u16>,
    protocol: Option<String>,
    download: Option<bool>,
    announce: Option<bool>,
}

#[allow(dead_code)]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileIn {
    id: Option<String>,
    file_name: String,
    size: u64,
    file_type: Option<String>,
    sha256: Option<String>,
    preview: Option<String>,
    metadata: Option<Value>,
}

#[derive(Deserialize)]
struct PrepareIn {
    info: InfoIn,
    files: BTreeMap<String, FileIn>,
}

fn peer_from_info(info: &InfoIn, ip: String) -> Option<LsPeer> {
    let fingerprint = info.fingerprint.clone().filter(|value| !value.trim().is_empty())?;
    let alias = info
        .alias
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Unknown device".to_string());
    Some(LsPeer {
        fingerprint,
        alias,
        device_model: info.device_model.clone().filter(|value| !value.is_empty()),
        device_type: info.device_type.clone().filter(|value| !value.is_empty()),
        ip,
        port: info.port.unwrap_or(MULTICAST_PORT),
        protocol: info
            .protocol
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "https".to_string())
            .to_ascii_lowercase(),
    })
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| format!("cannot write {}: {err}", path.display()))?;
        file.write_all(bytes).map_err(|err| format!("cannot write {}: {err}", path.display()))
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes).map_err(|err| format!("cannot write {}: {err}", path.display()))
    }
}

fn load_identity(state_dir: &Path) -> Result<(CertificateDer<'static>, Vec<u8>, String), String> {
    let cert_path = state_dir.join("cert.der");
    let key_path = state_dir.join("key.der");
    if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        if !cert.is_empty() && !key.is_empty() {
            let fingerprint = sha256_hex(&cert);
            return Ok((CertificateDer::from(cert), key, fingerprint));
        }
    }
    std::fs::create_dir_all(state_dir).map_err(|err| format!("cannot make {}: {err}", state_dir.display()))?;
    let key_pair = rcgen::KeyPair::generate().map_err(|err| format!("cannot make a key: {err}"))?;
    let params = rcgen::CertificateParams::new(vec!["localsend".to_string()]).map_err(|err| format!("certificate parameters: {err}"))?;
    let cert = params.self_signed(&key_pair).map_err(|err| format!("cannot sign the certificate: {err}"))?;
    let cert_der = cert.der().clone();
    let key_der = key_pair.serialize_der();
    write_private(&key_path, &key_der)?;
    std::fs::write(&cert_path, cert_der.as_ref()).map_err(|err| format!("cannot write {}: {err}", cert_path.display()))?;
    let fingerprint = sha256_hex(cert_der.as_ref());
    Ok((cert_der, key_der, fingerprint))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn private_key(key: &[u8]) -> PrivateKeyDer<'static> {
    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()))
}

#[derive(Debug)]
struct CaptureVerifier {
    captured: Arc<Mutex<Option<String>>>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for CaptureVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        *lock(&self.captured) = Some(sha256_hex(end_entity.as_ref()));
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn make_server_config(cert: &CertificateDer<'static>, key: &[u8]) -> Result<ServerConfig, String> {
    ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], private_key(key))
        .map_err(|err| format!("cannot use the stored identity: {err}"))
}

fn make_client_config(
    cert: &CertificateDer<'static>,
    key: &[u8],
    captured: Arc<Mutex<Option<String>>>,
) -> Result<ClientConfig, String> {
    let verifier = CaptureVerifier {
        captured,
        algorithms: provider().signature_verification_algorithms,
    };
    ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| err.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(vec![cert.clone()], private_key(key))
        .map_err(|err| format!("cannot use the stored identity: {err}"))
}

fn ok_result(paths: Vec<String>) -> LsResult {
    LsResult {
        ok: true,
        cancelled: false,
        error: None,
        paths,
    }
}

fn cancelled_result() -> LsResult {
    LsResult {
        ok: false,
        cancelled: true,
        error: None,
        paths: Vec::new(),
    }
}

fn error_result(message: String) -> LsResult {
    LsResult {
        ok: false,
        cancelled: false,
        error: Some(message),
        paths: Vec::new(),
    }
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

#[derive(Clone, Copy, PartialEq)]
enum Framing {
    Length(u64),
    Chunked,
    Empty,
    Eof,
}

struct Conn {
    stream: Box<dyn ReadWrite + Send>,
    tcp: Option<TcpStream>,
    buf: Vec<u8>,
}

impl Conn {
    fn new(stream: Box<dyn ReadWrite + Send>) -> Conn {
        Conn { stream, tcp: None, buf: Vec::new() }
    }

    fn set_read_timeout(&self, timeout: Duration) -> Result<(), String> {
        match &self.tcp {
            Some(tcp) => tcp.set_read_timeout(Some(timeout)).map_err(|err| err.to_string()),
            None => Ok(()),
        }
    }

    fn read_more(&mut self) -> Result<usize, String> {
        let mut tmp = [0u8; 16384];
        let count = self.stream.read(&mut tmp).map_err(|err| err.to_string())?;
        self.buf.extend_from_slice(&tmp[..count]);
        Ok(count)
    }

    fn read_head(&mut self) -> Result<Vec<u8>, String> {
        loop {
            if let Some(position) = find_subslice(&self.buf, b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..position + 4).collect();
                return Ok(head);
            }
            if self.buf.len() > HEADER_CAP {
                return Err("headers too large".to_string());
            }
            if self.read_more()? == 0 {
                return Err("connection closed".to_string());
            }
        }
    }

    fn read_line(&mut self) -> Result<Vec<u8>, String> {
        loop {
            if let Some(position) = self.buf.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.buf.drain(..position + 1).collect();
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.buf.len() > 8192 {
                return Err("line too large".to_string());
            }
            if self.read_more()? == 0 {
                return Err("connection closed".to_string());
            }
        }
    }

    fn read_exact_into_sink(&mut self, mut remaining: u64, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        while remaining > 0 {
            if !self.buf.is_empty() {
                let take = std::cmp::min(self.buf.len() as u64, remaining) as usize;
                let chunk: Vec<u8> = self.buf.drain(..take).collect();
                sink(&chunk)?;
                remaining -= take as u64;
                continue;
            }
            let want = std::cmp::min(remaining, CHUNK as u64) as usize;
            let mut tmp = vec![0u8; want];
            let count = self.stream.read(&mut tmp).map_err(|err| err.to_string())?;
            if count == 0 {
                return Err("connection closed".to_string());
            }
            sink(&tmp[..count])?;
            remaining -= count as u64;
        }
        Ok(())
    }

    fn read_exact_vec(&mut self, count: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(count);
        self.read_exact_into_sink(count as u64, &mut |chunk| {
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(out)
    }

    fn read_chunked_into_sink(&mut self, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        loop {
            let line = self.read_line()?;
            let text = String::from_utf8_lossy(&line);
            let size_text = text.split(';').next().unwrap_or("").trim();
            let size = u64::from_str_radix(size_text, 16).map_err(|_| "bad chunk size".to_string())?;
            if size == 0 {
                loop {
                    let trailer = self.read_line()?;
                    if trailer.is_empty() {
                        break;
                    }
                }
                return Ok(());
            }
            self.read_exact_into_sink(size, sink)?;
            let ending = self.read_exact_vec(2)?;
            if ending != b"\r\n" {
                return Err("bad chunk ending".to_string());
            }
        }
    }

    fn stream_body(&mut self, framing: Framing, sink: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        match framing {
            Framing::Length(count) => self.read_exact_into_sink(count, sink),
            Framing::Chunked => self.read_chunked_into_sink(sink),
            Framing::Empty => Ok(()),
            Framing::Eof => loop {
                if !self.buf.is_empty() {
                    let chunk: Vec<u8> = self.buf.drain(..).collect();
                    sink(&chunk)?;
                    continue;
                }
                let mut tmp = [0u8; 16384];
                let count = self.stream.read(&mut tmp).map_err(|err| err.to_string())?;
                if count == 0 {
                    return Ok(());
                }
                sink(&tmp[..count])?;
            },
        }
    }

    fn read_body_vec(&mut self, framing: Framing, cap: u64) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::new();
        let effective = match framing {
            Framing::Length(count) if count > cap => Framing::Length(cap),
            other => other,
        };
        let truncate = matches!(framing, Framing::Length(count) if count > cap) || framing == Framing::Eof;
        let result = self.stream_body(effective, &mut |chunk| {
            if out.len() as u64 + chunk.len() as u64 > cap {
                if truncate {
                    let room = cap.saturating_sub(out.len() as u64) as usize;
                    out.extend_from_slice(&chunk[..room]);
                    return Err("body too large".to_string());
                }
                return Err("body too large".to_string());
            }
            out.extend_from_slice(chunk);
            Ok(())
        });
        match result {
            Ok(()) => Ok(out),
            Err(err) if truncate && err == "body too large" => Ok(out),
            Err(err) => Err(err),
        }
    }

    fn discard_body(&mut self, framing: Framing, cap: u64) {
        let mut seen: u64 = 0;
        let _ = self.stream_body(framing, &mut |chunk| {
            seen = seen.saturating_add(chunk.len() as u64);
            if seen > cap {
                Err("discard limit".to_string())
            } else {
                Ok(())
            }
        });
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.stream.write_all(bytes).map_err(|err| err.to_string())
    }

    fn flush(&mut self) -> Result<(), String> {
        self.stream.flush().map_err(|err| err.to_string())
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn parse_head(bytes: &[u8]) -> Result<(String, HashMap<String, String>), String> {
    let text = String::from_utf8_lossy(bytes);
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("").to_string();
    if first.is_empty() {
        return Err("empty head".to_string());
    }
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Ok((first, headers))
}

fn framing_from_headers(headers: &HashMap<String, String>, response_status: Option<u16>) -> Framing {
    if let Some(encoding) = headers.get("transfer-encoding") {
        if encoding.to_ascii_lowercase().contains("chunked") {
            return Framing::Chunked;
        }
    }
    if let Some(length) = headers.get("content-length") {
        if let Ok(count) = length.trim().parse::<u64>() {
            return Framing::Length(count);
        }
    }
    match response_status {
        Some(204) | Some(304) => Framing::Empty,
        Some(_) => Framing::Eof,
        None => Framing::Empty,
    }
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
}

fn parse_request(bytes: &[u8]) -> Result<Request, String> {
    let (first, headers) = parse_head(bytes)?;
    let mut parts = first.split_whitespace();
    let method = parts.next().ok_or("bad request line")?.to_ascii_uppercase();
    let target = parts.next().ok_or("bad request line")?;
    let (path, query_text) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut query = HashMap::new();
    for pair in query_text.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((name, value)) => {
                query.insert(url_decode(name), url_decode(value));
            }
            None => {
                query.insert(url_decode(pair), String::new());
            }
        }
    }
    Ok(Request {
        method,
        path: url_decode(&path),
        query,
        headers,
    })
}

struct ResponseOut {
    status: u16,
    body: Vec<u8>,
    content_type: &'static str,
}

fn empty_response(status: u16) -> ResponseOut {
    ResponseOut {
        status,
        body: Vec::new(),
        content_type: "text/plain",
    }
}

fn json_response(status: u16, value: Value) -> ResponseOut {
    ResponseOut {
        status,
        body: serde_json::to_vec(&value).unwrap_or_default(),
        content_type: "application/json",
    }
}

fn error_response(status: u16, message: &str) -> ResponseOut {
    json_response(status, json!({ "error": message }))
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        500 => "Internal Server Error",
        _ => "Status",
    }
}

fn write_response(conn: &mut Conn, response: &ResponseOut) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
        response.status,
        status_text(response.status),
        response.body.len(),
        response.content_type
    );
    let _ = conn.write_all(head.as_bytes());
    if !response.body.is_empty() {
        let _ = conn.write_all(&response.body);
    }
    let _ = conn.flush();
}

struct PeerEntry {
    peer: LsPeer,
    last_seen: Instant,
    manual: bool,
}

#[derive(Clone)]
enum Decision {
    Accept(Option<PathBuf>),
    Reject,
}

struct OfferSlot {
    decision: Mutex<Option<Decision>>,
    cond: Condvar,
}

impl OfferSlot {
    fn new() -> OfferSlot {
        OfferSlot {
            decision: Mutex::new(None),
            cond: Condvar::new(),
        }
    }

    fn decide(&self, value: Decision) {
        let mut decision = lock(&self.decision);
        if decision.is_none() {
            *decision = Some(value);
        }
        self.cond.notify_all();
    }

    fn wait(&self, timeout: Duration) -> Option<Decision> {
        let deadline = Instant::now() + timeout;
        let mut decision = lock(&self.decision);
        loop {
            if let Some(value) = &*decision {
                return Some(value.clone());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (guard, _) = self
                .cond
                .wait_timeout(decision, remaining)
                .unwrap_or_else(|err| err.into_inner());
            decision = guard;
        }
    }
}

struct SessionFile {
    name: String,
    size: u64,
    sha256: Option<String>,
    token: String,
    dest: PathBuf,
    received: u64,
    done: bool,
}

struct Session {
    id: String,
    transfer: u64,
    total: u64,
    /// The folder the user accepted into; received paths must stay under it.
    base: PathBuf,
    files: Mutex<HashMap<String, SessionFile>>,
    cancelled: AtomicBool,
    finished_sent: AtomicBool,
    last_activity: Mutex<Instant>,
    progress_state: Mutex<(Instant, u64)>,
}

impl Session {
    fn touch(&self) {
        *lock(&self.last_activity) = Instant::now();
    }
}

enum ReceiveSlot {
    Idle,
    Pending(u64),
    Active(Arc<Session>),
}

struct Inner {
    alias: String,
    device_model: String,
    device_type: String,
    pin: String,
    inbox: PathBuf,
    cert: CertificateDer<'static>,
    key: Vec<u8>,
    fingerprint: String,
    port: u16,
    server_config: Arc<ServerConfig>,
    listener: Arc<dyn LsListener>,
    peers: Mutex<HashMap<String, PeerEntry>>,
    visible: AtomicBool,
    running: AtomicBool,
    stopped: AtomicBool,
    next_seq: AtomicU64,
    pending: Mutex<HashMap<u64, Arc<OfferSlot>>>,
    receive_slot: Mutex<ReceiveSlot>,
    outgoing: Mutex<HashMap<u64, Arc<AtomicBool>>>,
    discovery_enabled: bool,
    udp: Mutex<Option<Arc<UdpSocket>>>,
    discovery_bound: AtomicBool,
    discovery_gen: AtomicU64,
    active_conns: AtomicU64,
    last_register: Mutex<HashMap<String, Instant>>,
}

impl Inner {
    fn next_id(&self) -> u64 {
        ID_OFFSET | self.next_seq.fetch_add(1, Ordering::SeqCst)
    }

    fn info_value(&self, announce: Option<bool>) -> Value {
        info_value(&self.alias, &self.device_model, &self.device_type, &self.fingerprint, self.port, announce)
    }

    fn call_peers_changed(&self, peers: Vec<LsPeer>) {
        let listener = self.listener.clone();
        std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                listener.peers_changed(peers);
            }));
        });
    }

    fn call_offer(&self, offer: LsOffer) {
        let listener = self.listener.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            listener.offer(offer);
        }));
    }

    fn call_progress(&self, transfer: u64, done: u64, total: u64) {
        let listener = self.listener.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            listener.progress(transfer, done, total);
        }));
    }

    fn call_finished(&self, transfer: u64, result: LsResult) {
        let listener = self.listener.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            listener.finished(transfer, result);
        }));
    }

    fn call_text_received(&self, from_fingerprint: String, from_name: String, text: String) {
        let listener = self.listener.clone();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            listener.text_received(from_fingerprint, from_name, text);
        }));
    }

    fn peers_vec(&self) -> Vec<LsPeer> {
        let mut peers: Vec<LsPeer> = lock(&self.peers).values().map(|entry| entry.peer.clone()).filter(|peer| !peer.fingerprint.trim().eq_ignore_ascii_case(&self.fingerprint)).collect();
        peers.sort_by(|a, b| a.alias.to_ascii_lowercase().cmp(&b.alias.to_ascii_lowercase()).then_with(|| a.fingerprint.cmp(&b.fingerprint)));
        peers
    }

    fn notify_peers(&self) {
        let peers = self.peers_vec();
        self.call_peers_changed(peers);
    }

    fn is_self(&self, peer: &LsPeer, manual: bool) -> bool {
        peer.fingerprint.trim().eq_ignore_ascii_case(&self.fingerprint) || (!manual && own_address(&peer.ip))
    }

    fn upsert_peer(&self, peer: LsPeer, manual: bool) {
        if peer.fingerprint.trim().is_empty() || self.is_self(&peer, manual) {
            return;
        }
        let key = peer_key(&peer.fingerprint);
        let changed = {
            let mut peers = lock(&self.peers);
            match peers.get_mut(&key) {
                Some(entry) => {
                    let changed = !peer_same(&entry.peer, &peer);
                    entry.peer = peer;
                    entry.last_seen = Instant::now();
                    entry.manual = entry.manual || manual;
                    changed
                }
                None => {
                    peers.insert(
                        key,
                        PeerEntry {
                            peer,
                            last_seen: Instant::now(),
                            manual,
                        },
                    );
                    true
                }
            }
        };
        if changed {
            self.notify_peers();
        }
    }

    fn announce(&self, announce: bool) {
        if !self.visible.load(Ordering::SeqCst) || !self.running.load(Ordering::SeqCst) {
            return;
        }
        let socket = lock(&self.udp).clone();
        if let Some(socket) = socket {
            let message = self.info_value(Some(announce)).to_string();
            let _ = socket.send_to(message.as_bytes(), (MULTICAST_GROUP, MULTICAST_PORT));
        }
    }

    fn announce_burst(self: &Arc<Self>) {
        let inner = self.clone();
        std::thread::spawn(move || {
            let mut waited = 0;
            for delay in ANNOUNCE_BURST_MS {
                if delay > waited {
                    std::thread::sleep(Duration::from_millis(delay - waited));
                    waited = delay;
                }
                if !inner.running.load(Ordering::SeqCst) {
                    return;
                }
                inner.announce(true);
            }
        });
    }

    fn ensure_discovery(self: &Arc<Self>) {
        if !self.discovery_enabled || !self.running.load(Ordering::SeqCst) {
            return;
        }
        if self.discovery_bound.load(Ordering::SeqCst) {
            return;
        }
        let socket = {
            let mut slot = lock(&self.udp);
            if self.discovery_bound.load(Ordering::SeqCst) {
                return;
            }
            let bound = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, MULTICAST_PORT));
            let (created, is_bound) = match bound {
                Ok(socket) => {
                    let _ = socket.join_multicast_v4(&MULTICAST_GROUP, &Ipv4Addr::UNSPECIFIED);
                    (Some(socket), true)
                }
                Err(_) if slot.is_some() => return,
                Err(_) => (UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok(), false),
            };
            match created {
                Some(socket) => {
                    let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
                    let _ = socket.set_multicast_loop_v4(true);
                    let socket = Arc::new(socket);
                    *slot = Some(socket.clone());
                    self.discovery_bound.store(is_bound, Ordering::SeqCst);
                    socket
                }
                None => return,
            }
        };
        let generation = self.discovery_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = self.clone();
        std::thread::spawn(move || inner.discovery_loop(socket, generation));
    }

    fn discovery_loop(self: Arc<Self>, socket: Arc<UdpSocket>, generation: u64) {
        let mut buf = vec![0u8; 65536];
        while self.running.load(Ordering::SeqCst) && self.discovery_gen.load(Ordering::SeqCst) == generation {
            match socket.recv_from(&mut buf) {
                Ok((count, source)) => {
                    let parsed: Result<InfoIn, _> = serde_json::from_slice(&buf[..count]);
                    if let Ok(info) = parsed {
                        let announce = info.announce == Some(true);
                        if let Some(peer) = peer_from_info(&info, source.ip().to_string()) {
                            let own = self.is_self(&peer, false);
                            self.upsert_peer(peer.clone(), false);
                            if announce && !own && self.visible.load(Ordering::SeqCst) {
                                let should_register = {
                                    let mut last = lock(&self.last_register);
                                    let key = peer_key(&peer.fingerprint);
                                    match last.get(&key) {
                                        Some(when) if when.elapsed() < Duration::from_secs(15) => false,
                                        _ => {
                                            last.insert(key, Instant::now());
                                            true
                                        }
                                    }
                                };
                                if should_register {
                                    let inner = self.clone();
                                    std::thread::spawn(move || inner.register_back(peer));
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    if err.kind() != std::io::ErrorKind::WouldBlock && err.kind() != std::io::ErrorKind::TimedOut {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
    }

    fn register_back(self: Arc<Self>, peer: LsPeer) {
        let body = serde_json::to_vec(&self.info_value(None)).unwrap_or_default();
        let result = http_request(
            &self,
            &peer,
            "POST",
            "/api/localsend/v2/register",
            Some("application/json"),
            RequestBody::Bytes(&body),
            Duration::from_secs(10),
            Duration::from_secs(10),
            None,
            None,
        );
        let mut registered = false;
        if let Ok(response) = result {
            if response.status == 200 {
                if let Ok(info) = serde_json::from_slice::<InfoIn>(&response.body) {
                    if let Some(updated) = peer_from_info(&info, peer.ip.clone()) {
                        self.upsert_peer(updated, false);
                        registered = true;
                    }
                }
            }
        }
        if !registered {
            self.announce(false);
        }
    }

    fn prune_peers(&self) {
        if !self.discovery_enabled {
            return;
        }
        let changed = {
            let mut peers = lock(&self.peers);
            let before = peers.len();
            peers.retain(|_, entry| entry.manual || entry.last_seen.elapsed() <= Duration::from_secs(90));
            peers.len() != before
        };
        if changed {
            self.notify_peers();
        }
    }

    fn watchdog(&self) {
        let session = {
            let slot = lock(&self.receive_slot);
            match &*slot {
                ReceiveSlot::Active(session) => Some(session.clone()),
                _ => None,
            }
        };
        if let Some(session) = session {
            if lock(&session.last_activity).elapsed() > Duration::from_secs(180) {
                session.cancelled.store(true, Ordering::SeqCst);
                self.finish_session(&session, error_result("Transfer timed out".to_string()));
            }
        }
    }

    fn periodic_loop(self: Arc<Self>) {
        let mut tick: u64 = 0;
        while self.running.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(1));
            if !self.running.load(Ordering::SeqCst) {
                break;
            }
            tick += 1;
            if tick % 5 == 0 {
                self.prune_peers();
                self.watchdog();
            }
            if tick % 10 == 0 && !self.discovery_bound.load(Ordering::SeqCst) {
                self.ensure_discovery();
            }
            if tick % 30 == 0 {
                self.announce(true);
            }
        }
    }

    fn emit_receive_progress(&self, session: &Session, force: bool) {
        let done: u64 = lock(&session.files)
            .values()
            .map(|file| std::cmp::min(file.received, file.size))
            .sum();
        let should_emit = {
            let mut state = lock(&session.progress_state);
            let emit = force || done == session.total || done >= state.1.saturating_add(256 * 1024) || state.0.elapsed() >= Duration::from_millis(200);
            if emit {
                *state = (Instant::now(), done);
            }
            emit
        };
        if should_emit {
            self.call_progress(session.transfer, done, session.total);
        }
    }

    fn finish_session(&self, session: &Arc<Session>, result: LsResult) {
        if session.finished_sent.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut slot = lock(&self.receive_slot);
            let matches = match &*slot {
                ReceiveSlot::Active(active) => active.id == session.id,
                _ => false,
            };
            if matches {
                *slot = ReceiveSlot::Idle;
            }
        }
        self.call_finished(session.transfer, result);
    }

    fn clear_pending(&self, transfer: u64) {
        let mut slot = lock(&self.receive_slot);
        if matches!(&*slot, ReceiveSlot::Pending(id) if *id == transfer) {
            *slot = ReceiveSlot::Idle;
        }
    }
}

fn peer_same(a: &LsPeer, b: &LsPeer) -> bool {
    a.fingerprint == b.fingerprint
        && a.alias == b.alias
        && a.device_model == b.device_model
        && a.device_type == b.device_type
        && a.ip == b.ip
        && a.port == b.port
        && a.protocol == b.protocol
}

fn serve_loop(inner: Arc<Inner>, listener: TcpListener) {
    while inner.running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((tcp, _)) => {
                if !inner.running.load(Ordering::SeqCst) {
                    break;
                }
                if inner.active_conns.fetch_add(1, Ordering::SeqCst) >= 64 {
                    inner.active_conns.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let inner = inner.clone();
                std::thread::spawn(move || {
                    handle_conn(inner.clone(), tcp);
                    inner.active_conns.fetch_sub(1, Ordering::SeqCst);
                });
            }
            Err(_) => {
                if inner.running.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

fn handle_conn(inner: Arc<Inner>, tcp: TcpStream) {
    let source_ip = tcp.peer_addr().map(|addr| addr.ip().to_string()).unwrap_or_default();
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(30)));
    let _ = tcp.set_nodelay(true);
    let connection = match ServerConnection::new(inner.server_config.clone()) {
        Ok(connection) => connection,
        Err(_) => return,
    };
    let tcp_clone = tcp.try_clone().ok();
    let tls = StreamOwned::new(connection, tcp);
    let mut conn = Conn::new(Box::new(tls));
    conn.tcp = tcp_clone;
    let head = match conn.read_head() {
        Ok(head) => head,
        Err(_) => return,
    };
    let request = match parse_request(&head) {
        Ok(request) => request,
        Err(_) => {
            write_response(&mut conn, &error_response(400, "bad request"));
            return;
        }
    };
    if let Some(expect) = request.headers.get("expect") {
        if expect.to_ascii_lowercase().contains("100-continue") {
            let _ = conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            let _ = conn.flush();
        }
    }
    if request.path == "/api/localsend/v2/upload" || request.path == "/api/localsend/v2/prepare-upload" {
        let _ = conn.set_read_timeout(Duration::from_secs(120));
    }
    let response = dispatch(&inner, &mut conn, &request, &source_ip);
    write_response(&mut conn, &response);
}

fn dispatch(inner: &Inner, conn: &mut Conn, request: &Request, source_ip: &str) -> ResponseOut {
    match request.path.as_str() {
        "/api/localsend/v2/info" => {
            if request.method == "GET" {
                json_response(200, inner.info_value(None))
            } else {
                error_response(405, "method not allowed")
            }
        }
        "/api/localsend/v2/register" => {
            if request.method == "POST" {
                handle_register(inner, conn, request, source_ip)
            } else {
                error_response(405, "method not allowed")
            }
        }
        "/api/localsend/v2/prepare-upload" => {
            if request.method == "POST" {
                handle_prepare(inner, conn, request, source_ip)
            } else {
                error_response(405, "method not allowed")
            }
        }
        "/api/localsend/v2/upload" => {
            if request.method == "POST" {
                handle_upload(inner, conn, request)
            } else {
                error_response(405, "method not allowed")
            }
        }
        "/api/localsend/v2/cancel" => {
            if request.method == "POST" {
                handle_cancel(inner, request)
            } else {
                error_response(405, "method not allowed")
            }
        }
        _ => error_response(404, "not found"),
    }
}

fn handle_register(inner: &Inner, conn: &mut Conn, request: &Request, source_ip: &str) -> ResponseOut {
    let framing = framing_from_headers(&request.headers, None);
    if let Framing::Length(count) = framing {
        if count > SMALL_BODY_CAP {
            return error_response(413, "body too large");
        }
    }
    let body = match conn.read_body_vec(framing, SMALL_BODY_CAP) {
        Ok(body) => body,
        Err(err) if err == "body too large" => return error_response(413, "body too large"),
        Err(_) => return error_response(400, "bad body"),
    };
    let info: InfoIn = match serde_json::from_slice(&body) {
        Ok(info) => info,
        Err(_) => return error_response(400, "bad json"),
    };
    match peer_from_info(&info, source_ip.to_string()) {
        Some(peer) => inner.upsert_peer(peer, false),
        None => return error_response(400, "missing fingerprint"),
    }
    json_response(200, inner.info_value(None))
}

fn handle_cancel(inner: &Inner, request: &Request) -> ResponseOut {
    let session_id = match request.query.get("sessionId") {
        Some(value) if !value.is_empty() => value.clone(),
        _ => return error_response(400, "missing sessionId"),
    };
    let session = {
        let slot = lock(&inner.receive_slot);
        match &*slot {
            ReceiveSlot::Active(session) if session.id == session_id => Some(session.clone()),
            _ => None,
        }
    };
    if let Some(session) = session {
        session.cancelled.store(true, Ordering::SeqCst);
        inner.finish_session(&session, cancelled_result());
    }
    empty_response(200)
}

struct PreparedFile {
    id: String,
    name: String,
    size: u64,
    file_type: String,
    sha256: Option<String>,
    preview: Option<String>,
}

fn handle_prepare(inner: &Inner, conn: &mut Conn, request: &Request, _source_ip: &str) -> ResponseOut {
    let framing = framing_from_headers(&request.headers, None);
    if let Framing::Length(count) = framing {
        if count > PREPARE_CAP {
            return error_response(413, "body too large");
        }
    }
    let body = match conn.read_body_vec(framing, PREPARE_CAP) {
        Ok(body) => body,
        Err(err) if err == "body too large" => return error_response(413, "body too large"),
        Err(_) => return error_response(400, "bad body"),
    };
    let prepare: PrepareIn = match serde_json::from_slice(&body) {
        Ok(prepare) => prepare,
        Err(_) => return error_response(400, "bad json"),
    };
    if !inner.visible.load(Ordering::SeqCst) {
        return error_response(403, "not visible");
    }
    if !inner.pin.is_empty() {
        let given = request.query.get("pin").map(|p| p.as_str()).unwrap_or("");
        let ok = given.len() == inner.pin.len() && given.bytes().zip(inner.pin.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
        if !ok {
            return error_response(401, "pin required");
        }
    }
    if prepare.files.is_empty() {
        return error_response(400, "no files");
    }
    let from_fingerprint = prepare.info.fingerprint.clone().unwrap_or_default();
    let from_name = prepare
        .info
        .alias
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Unknown device".to_string());
    let mut files: Vec<PreparedFile> = Vec::new();
    for (id, file) in prepare.files {
        files.push(PreparedFile {
            id,
            name: sanitize_rel_path(&file.file_name),
            size: file.size,
            file_type: file.file_type.unwrap_or_default(),
            sha256: file.sha256.filter(|value| !value.trim().is_empty()).map(|value| value.to_ascii_lowercase()),
            preview: file.preview.filter(|value| value.len() <= PREVIEW_CAP),
        });
    }
    let is_text = files.len() == 1
        && files[0].file_type.to_ascii_lowercase().starts_with("text/plain")
        && files[0].preview.is_some();
    let total_bytes: u64 = files.iter().fold(0u64, |sum, file| sum.saturating_add(file.size));
    let transfer = inner.next_id();
    {
        let mut slot = lock(&inner.receive_slot);
        match &*slot {
            ReceiveSlot::Idle => *slot = ReceiveSlot::Pending(transfer),
            _ => return error_response(409, "busy"),
        }
    }
    let names: Vec<String> = if is_text {
        vec!["Text message".to_string()]
    } else {
        let mut names: Vec<String> = Vec::new();
        for file in &files {
            let top = file.name.split('/').next().unwrap_or_default().to_string();
            if !names.contains(&top) {
                names.push(top);
            }
        }
        names.sort();
        names
    };
    let from_os = prepare
        .info
        .device_type
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| prepare.info.device_model.clone().filter(|value| !value.is_empty()))
        .unwrap_or_default();
    let offer = LsOffer {
        id: transfer,
        transfer,
        from_fingerprint: from_fingerprint.clone(),
        from_name: from_name.clone(),
        from_os,
        names,
        file_count: files.len() as u64,
        total_bytes,
        text: if is_text { files[0].preview.clone() } else { None },
    };
    let slot = Arc::new(OfferSlot::new());
    lock(&inner.pending).insert(transfer, slot.clone());
    inner.call_offer(offer);
    let decision = slot.wait(Duration::from_secs(120));
    lock(&inner.pending).remove(&transfer);
    match decision {
        None => {
            inner.clear_pending(transfer);
            inner.call_finished(
                transfer,
                LsResult {
                    ok: false,
                    cancelled: true,
                    error: Some("Offer timed out".to_string()),
                    paths: Vec::new(),
                },
            );
            error_response(403, "timed out")
        }
        Some(Decision::Reject) => {
            inner.clear_pending(transfer);
            inner.call_finished(transfer, cancelled_result());
            error_response(403, "rejected")
        }
        Some(Decision::Accept(_)) if is_text => {
            inner.clear_pending(transfer);
            let text = files[0].preview.clone().unwrap_or_default();
            inner.call_text_received(from_fingerprint, from_name, text);
            inner.call_finished(transfer, ok_result(Vec::new()));
            empty_response(204)
        }
        Some(Decision::Accept(dest_dir)) => {
            if !inner.running.load(Ordering::SeqCst) {
                inner.clear_pending(transfer);
                inner.call_finished(transfer, cancelled_result());
                return error_response(403, "stopped");
            }
            let session_id = random_hex(16);
            let session_dir = dest_dir.unwrap_or_else(|| inner.inbox.clone());
            let mut reserved: HashSet<PathBuf> = HashSet::new();
            let mut session_files: HashMap<String, SessionFile> = HashMap::new();
            let mut tokens = Map::new();
            for file in &files {
                let token = random_hex(16);
                let dest = dedupe_dest(&session_dir, &file.name, &reserved);
                reserved.insert(dest.clone());
                tokens.insert(file.id.clone(), json!(token));
                session_files.insert(
                    file.id.clone(),
                    SessionFile {
                        name: file.name.clone(),
                        size: file.size,
                        sha256: file.sha256.clone(),
                        token,
                        dest,
                        received: 0,
                        done: false,
                    },
                );
            }
            let session = Arc::new(Session {
                id: session_id.clone(),
                transfer,
                total: total_bytes,
                base: session_dir.clone(),
                files: Mutex::new(session_files),
                cancelled: AtomicBool::new(false),
                finished_sent: AtomicBool::new(false),
                last_activity: Mutex::new(Instant::now()),
                progress_state: Mutex::new((Instant::now(), 0)),
            });
            {
                let mut slot = lock(&inner.receive_slot);
                match &*slot {
                    ReceiveSlot::Pending(id) if *id == transfer => {
                        *slot = ReceiveSlot::Active(session);
                    }
                    _ => {
                        drop(slot);
                        inner.call_finished(transfer, cancelled_result());
                        return error_response(409, "busy");
                    }
                }
            }
            json_response(
                200,
                json!({
                    "sessionId": session_id,
                    "files": Value::Object(tokens)
                }),
            )
        }
    }
}

fn handle_upload(inner: &Inner, conn: &mut Conn, request: &Request) -> ResponseOut {
    let session_id = request.query.get("sessionId").cloned().unwrap_or_default();
    let file_id = request.query.get("fileId").cloned().unwrap_or_default();
    let token = request.query.get("token").cloned().unwrap_or_default();
    if session_id.is_empty() || file_id.is_empty() || token.is_empty() {
        return error_response(400, "missing sessionId, fileId or token");
    }
    let framing = framing_from_headers(&request.headers, None);
    let session = {
        let slot = lock(&inner.receive_slot);
        match &*slot {
            ReceiveSlot::Active(session) if session.id == session_id => Some(session.clone()),
            _ => None,
        }
    };
    let session = match session {
        Some(session) => session,
        None => {
            conn.discard_body(framing, DRAIN_CAP);
            return error_response(404, "unknown session");
        }
    };
    session.touch();
    let file_info = {
        let files = lock(&session.files);
        files.get(&file_id).map(|file| (file.token.clone(), file.size, file.dest.clone(), file.done, file.sha256.clone()))
    };
    let (expected_token, size, dest, already_done, expected_sha) = match file_info {
        Some(info) => info,
        None => {
            conn.discard_body(framing, DRAIN_CAP);
            return error_response(404, "unknown file");
        }
    };
    if token != expected_token {
        conn.discard_body(framing, DRAIN_CAP);
        return error_response(403, "invalid token");
    }
    if already_done {
        conn.discard_body(framing, u64::MAX);
        return empty_response(200);
    }
    if session.cancelled.load(Ordering::SeqCst) {
        conn.discard_body(framing, DRAIN_CAP);
        return error_response(403, "cancelled");
    }
    if let Framing::Length(count) = framing {
        if count != size {
            conn.discard_body(framing, DRAIN_CAP);
            return error_response(400, "size mismatch");
        }
    }
    let session_dir = match dest.parent() {
        Some(parent) => parent.to_path_buf(),
        None => return error_response(500, "bad destination"),
    };
    // a folder already in the destination that is a link would let the file land wherever it points
    if symlink_below(&session.base, &session_dir) {
        conn.discard_body(framing, DRAIN_CAP);
        inner.finish_session(&session, error_result("a folder in the destination is a link".to_string()));
        return error_response(403, "destination contains a link");
    }
    if let Err(err) = std::fs::create_dir_all(&session_dir) {
        return error_response(500, &format!("cannot make inbox folder: {err}"));
    }
    let dest_name = dest.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "file".to_string());
    let part_path = session_dir.join(format!("{dest_name}.part"));
    // (creating through a link left at the staging name would write wherever it points)
    if std::fs::symlink_metadata(&part_path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        let _ = std::fs::remove_file(&part_path);
    }
    let mut out_file = match std::fs::File::create(&part_path) {
        Ok(file) => file,
        Err(err) => return error_response(500, &format!("cannot write file: {err}")),
    };
    {
        let mut files = lock(&session.files);
        if let Some(file) = files.get_mut(&file_id) {
            file.received = 0;
        }
    }
    inner.emit_receive_progress(&session, false);
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut written: u64 = 0;
    let stream_result = {
        let session_ref = &session;
        let file_id_ref = &file_id;
        let mut sink = |chunk: &[u8]| -> Result<(), String> {
            if session_ref.cancelled.load(Ordering::SeqCst) {
                return Err("cancelled".to_string());
            }
            if written.saturating_add(chunk.len() as u64) > size {
                return Err("too large".to_string());
            }
            out_file.write_all(chunk).map_err(|err| err.to_string())?;
            hasher.update(chunk);
            written += chunk.len() as u64;
            {
                let mut files = lock(&session_ref.files);
                if let Some(file) = files.get_mut(file_id_ref) {
                    file.received = written;
                }
            }
            session_ref.touch();
            inner.emit_receive_progress(session_ref, false);
            Ok(())
        };
        conn.stream_body(framing, &mut sink)
    };
    let flush_result = out_file.flush();
    drop(out_file);
    let reset_received = |inner: &Inner, session: &Session| {
        {
            let mut files = lock(&session.files);
            if let Some(file) = files.get_mut(&file_id) {
                file.received = 0;
            }
        }
        inner.emit_receive_progress(session, true);
    };
    if let Err(err) = stream_result {
        let _ = std::fs::remove_file(&part_path);
        reset_received(inner, &session);
        if session.cancelled.load(Ordering::SeqCst) || err == "cancelled" {
            inner.finish_session(&session, cancelled_result());
            return error_response(403, "cancelled");
        }
        if err == "too large" {
            return error_response(400, "size mismatch");
        }
        return error_response(500, &err);
    }
    if let Err(err) = flush_result {
        let _ = std::fs::remove_file(&part_path);
        reset_received(inner, &session);
        return error_response(500, &err.to_string());
    }
    if written != size {
        let _ = std::fs::remove_file(&part_path);
        reset_received(inner, &session);
        return error_response(400, "size mismatch");
    }
    if let Some(expected) = &expected_sha {
        let actual = hex_lower(hasher.finish().as_ref());
        if actual != *expected {
            let _ = std::fs::remove_file(&part_path);
            reset_received(inner, &session);
            return error_response(422, "sha256 mismatch");
        }
    }
    let mut final_dest = dest.clone();
    if final_dest.exists() {
        let reserved: HashSet<PathBuf> = lock(&session.files).values().map(|file| file.dest.clone()).collect();
        final_dest = dedupe_dest(&session_dir, &dest_name, &reserved);
    }
    if let Err(err) = std::fs::rename(&part_path, &final_dest) {
        let _ = std::fs::remove_file(&part_path);
        reset_received(inner, &session);
        return error_response(500, &format!("cannot save file: {err}"));
    }
    let all_done_paths = {
        let mut files = lock(&session.files);
        if let Some(file) = files.get_mut(&file_id) {
            file.done = true;
            file.received = file.size;
            file.dest = final_dest.clone();
        }
        if files.values().all(|file| file.done) {
            let mut entries: Vec<(String, String)> = files
                .values()
                .map(|file| (file.name.clone(), file.dest.to_string_lossy().into_owned()))
                .collect();
            entries.sort();
            Some(entries.into_iter().map(|(_, path)| path).collect::<Vec<String>>())
        } else {
            None
        }
    };
    session.touch();
    inner.emit_receive_progress(&session, true);
    if let Some(paths) = all_done_paths {
        inner.finish_session(&session, ok_result(paths));
    }
    empty_response(200)
}

enum RequestBody<'a> {
    Empty,
    Bytes(&'a [u8]),
    File(&'a Path, u64),
}

struct ClientResponse {
    status: u16,
    body: Vec<u8>,
}

fn http_request(
    inner: &Inner,
    peer: &LsPeer,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: RequestBody<'_>,
    read_timeout: Duration,
    write_timeout: Duration,
    cancel: Option<&AtomicBool>,
    mut progress: Option<&mut dyn FnMut(u64)>,
) -> Result<ClientResponse, String> {
    let address = (peer.ip.as_str(), peer.port)
        .to_socket_addrs()
        .map_err(|err| format!("cannot resolve {}: {err}", peer.ip))?
        .next()
        .ok_or_else(|| format!("cannot resolve {}", peer.ip))?;
    let tcp = TcpStream::connect_timeout(&address, Duration::from_secs(10))
        .map_err(|err| format!("cannot connect to {}:{}: {err}", peer.ip, peer.port))?;
    let _ = tcp.set_read_timeout(Some(read_timeout));
    let _ = tcp.set_write_timeout(Some(write_timeout));
    let _ = tcp.set_nodelay(true);
    let body_len: u64 = match &body {
        RequestBody::Empty => 0,
        RequestBody::Bytes(bytes) => bytes.len() as u64,
        RequestBody::File(_, size) => *size,
    };
    let mut conn = if peer.protocol.eq_ignore_ascii_case("http") {
        Conn::new(Box::new(tcp))
    } else {
        let captured = Arc::new(Mutex::new(None));
        let config = make_client_config(&inner.cert, &inner.key, captured.clone())?;
        let server_name = match peer.ip.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => ServerName::IpAddress(ip.into()),
            Ok(IpAddr::V6(ip)) => ServerName::IpAddress(ip.into()),
            Err(_) => ServerName::try_from("localsend").map_err(|err| err.to_string())?,
        };
        let connection = ClientConnection::new(Arc::new(config), server_name).map_err(|err| err.to_string())?;
        let mut tls = StreamOwned::new(connection, tcp);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock).map_err(|err| format!("TLS handshake failed: {err}"))?;
        }
        if !peer.fingerprint.trim().is_empty() {
            let actual = lock(&captured).clone().unwrap_or_default();
            if !actual.eq_ignore_ascii_case(peer.fingerprint.trim()) {
                return Err(format!(
                    "fingerprint mismatch for {}: expected {}, got {}",
                    peer.alias, peer.fingerprint, actual
                ));
            }
        }
        Conn::new(Box::new(tls))
    };
    let host = if peer.ip.contains(':') {
        format!("[{}]:{}", peer.ip, peer.port)
    } else {
        format!("{}:{}", peer.ip, peer.port)
    };
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {body_len}\r\nConnection: close\r\nUser-Agent: rustyfiles\r\n"
    );
    if let Some(content_type) = content_type {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    head.push_str("\r\n");
    conn.write_all(head.as_bytes())?;
    match body {
        RequestBody::Empty => {}
        RequestBody::Bytes(bytes) => {
            let mut sent: u64 = 0;
            for chunk in bytes.chunks(CHUNK) {
                if let Some(flag) = cancel {
                    if flag.load(Ordering::SeqCst) {
                        return Err("cancelled".to_string());
                    }
                }
                conn.write_all(chunk)?;
                sent += chunk.len() as u64;
                if let Some(callback) = &mut progress {
                    (**callback)(sent);
                }
            }
        }
        RequestBody::File(path, size) => {
            let mut file = std::fs::File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
            let mut sent: u64 = 0;
            let mut buf = vec![0u8; CHUNK];
            while sent < size {
                if let Some(flag) = cancel {
                    if flag.load(Ordering::SeqCst) {
                        return Err("cancelled".to_string());
                    }
                }
                let want = std::cmp::min(CHUNK as u64, size - sent) as usize;
                let count = file.read(&mut buf[..want]).map_err(|err| err.to_string())?;
                if count == 0 {
                    return Err(format!("file {} changed size while sending", path.display()));
                }
                conn.write_all(&buf[..count])?;
                sent += count as u64;
                if let Some(callback) = &mut progress {
                    (**callback)(sent);
                }
            }
        }
    }
    conn.flush()?;
    let head = conn.read_head()?;
    let (first, headers) = parse_head(&head)?;
    let status: u16 = first
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .ok_or_else(|| "bad response".to_string())?;
    let framing = framing_from_headers(&headers, Some(status));
    let response_body = conn.read_body_vec(framing, RESPONSE_CAP)?;
    Ok(ClientResponse {
        status,
        body: response_body,
    })
}

fn best_effort_cancel(inner: &Inner, peer: &LsPeer, session_id: &str) {
    let path = format!("/api/localsend/v2/cancel?sessionId={}", url_encode(session_id));
    let _ = http_request(
        inner,
        peer,
        "POST",
        &path,
        None,
        RequestBody::Empty,
        Duration::from_secs(5),
        Duration::from_secs(5),
        None,
        None,
    );
}

fn hash_file(path: &Path, cancel: &AtomicBool) -> Result<(String, u64), String> {
    let mut file = std::fs::File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut total: u64 = 0;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("cancelled".to_string());
        }
        let count = file.read(&mut buf).map_err(|err| err.to_string())?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
        total += count as u64;
    }
    Ok((hex_lower(hasher.finish().as_ref()), total))
}

fn run_send_inner(inner: &Inner, peer: &LsPeer, mut files: Vec<OutgoingFile>, cancel: &AtomicBool, transfer: u64) -> LsResult {
    for file in &mut files {
        if cancel.load(Ordering::SeqCst) {
            return cancelled_result();
        }
        match &file.source {
            OutSource::Path(path) => match hash_file(path, cancel) {
                Ok((sha, size)) => {
                    file.sha256 = Some(sha);
                    file.size = size;
                }
                Err(err) if err == "cancelled" => return cancelled_result(),
                Err(err) => return error_result(err),
            },
            OutSource::Bytes(bytes) => {
                file.sha256 = Some(sha256_hex(bytes));
                file.size = bytes.len() as u64;
            }
        }
    }
    let body = match serde_json::to_vec(&prepare_value(inner.info_value(None), &files)) {
        Ok(body) => body,
        Err(err) => return error_result(err.to_string()),
    };
    let response = http_request(
        inner,
        peer,
        "POST",
        "/api/localsend/v2/prepare-upload",
        Some("application/json"),
        RequestBody::Bytes(&body),
        Duration::from_secs(180),
        Duration::from_secs(30),
        None,
        None,
    );
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            if cancel.load(Ordering::SeqCst) {
                return cancelled_result();
            }
            return error_result(format!("Could not reach {}: {err}", peer.alias));
        }
    };
    if cancel.load(Ordering::SeqCst) && response.status != 200 && response.status != 204 {
        return cancelled_result();
    }
    match response.status {
        204 => return ok_result(Vec::new()),
        401 => {
            return error_result(
                "The other device asks for a PIN, which cannot be entered here yet; turn its PIN off and try again.".to_string(),
            );
        }
        403 => return error_result("Rejected by receiver".to_string()),
        409 => return error_result("Receiver is busy with another transfer".to_string()),
        200 => {}
        status => return error_result(format!("Receiver answered {status} to the transfer request")),
    }
    let value: Value = match serde_json::from_slice(&response.body) {
        Ok(value) => value,
        Err(_) => return error_result("Receiver sent a bad transfer response".to_string()),
    };
    let session_id = value.get("sessionId").and_then(|value| value.as_str()).unwrap_or("").to_string();
    let tokens = value.get("files").and_then(|value| value.as_object()).cloned().unwrap_or_default();
    if session_id.is_empty() {
        return error_result("Receiver sent a bad transfer response".to_string());
    }
    let mut accepted: Vec<(&OutgoingFile, String)> = Vec::new();
    for file in &files {
        if let Some(token) = tokens.get(&file.id).and_then(|value| value.as_str()) {
            accepted.push((file, token.to_string()));
        }
    }
    if accepted.is_empty() {
        best_effort_cancel(inner, peer, &session_id);
        return error_result("Rejected by receiver".to_string());
    }
    if cancel.load(Ordering::SeqCst) {
        best_effort_cancel(inner, peer, &session_id);
        return cancelled_result();
    }
    let total: u64 = accepted.iter().fold(0u64, |sum, (file, _)| sum.saturating_add(file.size));
    inner.call_progress(transfer, 0, total);
    let mut done_before: u64 = 0;
    let mut last_emit = Instant::now();
    let mut last_done: u64 = 0;
    for (file, token) in accepted {
        if cancel.load(Ordering::SeqCst) {
            best_effort_cancel(inner, peer, &session_id);
            return cancelled_result();
        }
        let path = format!(
            "/api/localsend/v2/upload?sessionId={}&fileId={}&token={}",
            url_encode(&session_id),
            url_encode(&file.id),
            url_encode(&token)
        );
        let response = {
            let base = done_before;
            let mut callback = |sent: u64| {
                let done = base.saturating_add(sent);
                if done == total || done >= last_done.saturating_add(256 * 1024) || last_emit.elapsed() >= Duration::from_millis(200) {
                    last_done = done;
                    last_emit = Instant::now();
                    inner.call_progress(transfer, done, total);
                }
            };
            let request_body = match &file.source {
                OutSource::Path(path) => RequestBody::File(path, file.size),
                OutSource::Bytes(bytes) => RequestBody::Bytes(bytes),
            };
            http_request(
                inner,
                peer,
                "POST",
                &path,
                Some("application/octet-stream"),
                request_body,
                Duration::from_secs(120),
                Duration::from_secs(120),
                Some(cancel),
                Some(&mut callback),
            )
        };
        match response {
            Ok(response) if response.status == 200 => {
                done_before = done_before.saturating_add(file.size);
                last_done = done_before;
                last_emit = Instant::now();
                inner.call_progress(transfer, done_before, total);
            }
            Ok(response) if response.status == 422 => {
                best_effort_cancel(inner, peer, &session_id);
                return error_result(format!("Receiver reported a checksum mismatch for {}", file.name));
            }
            Ok(response) => {
                best_effort_cancel(inner, peer, &session_id);
                if cancel.load(Ordering::SeqCst) {
                    return cancelled_result();
                }
                return error_result(format!("Upload of {} failed with status {}", file.name, response.status));
            }
            Err(err) => {
                best_effort_cancel(inner, peer, &session_id);
                if cancel.load(Ordering::SeqCst) || err == "cancelled" {
                    return cancelled_result();
                }
                return error_result(format!("Upload of {} failed: {err}", file.name));
            }
        }
    }
    ok_result(Vec::new())
}

fn run_send(inner: Arc<Inner>, transfer: u64, peer: LsPeer, files: Vec<OutgoingFile>, cancel: Arc<AtomicBool>) {
    let result = run_send_inner(&inner, &peer, files, &cancel, transfer);
    lock(&inner.outgoing).remove(&transfer);
    inner.call_finished(transfer, result);
}

fn spawn_send(inner: &Arc<Inner>, peer: LsPeer, files: Vec<OutgoingFile>) -> u64 {
    let transfer = inner.next_id();
    let cancel = Arc::new(AtomicBool::new(false));
    lock(&inner.outgoing).insert(transfer, cancel.clone());
    let inner = inner.clone();
    std::thread::spawn(move || run_send(inner, transfer, peer, files, cancel));
    transfer
}

fn collect_outgoing(path: &Path, files: &mut Vec<OutgoingFile>) -> Result<(), String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{} has no name", path.display()))?;
    walk_outgoing(path, &name, files)
}

fn walk_outgoing(path: &Path, rel: &str, files: &mut Vec<OutgoingFile>) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| format!("cannot read {}: {err}", path.display()))?;
    if meta.is_dir() {
        let mut children: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|err| format!("cannot read {}: {err}", path.display()))?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for child in children {
            let child_name = child.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            walk_outgoing(&child, &format!("{rel}/{child_name}"), files)?;
        }
        return Ok(());
    }
    let followed = if meta.file_type().is_symlink() { std::fs::metadata(path).ok() } else { Some(meta) };
    let Some(meta) = followed.filter(|m| m.is_file()) else {
        return Ok(());
    };
    let name = sanitize_rel_path(rel);
    files.push(OutgoingFile {
        id: uuid_string(),
        file_type: mime_for_name(&name),
        name,
        size: meta.len(),
        sha256: None,
        preview: None,
        source: OutSource::Path(path.to_path_buf()),
    });
    Ok(())
}

impl Engine {
    pub(crate) fn start(config: LsConfig, listener: Arc<dyn LsListener>) -> Result<Arc<Self>, String> {
        if config.state_dir.trim().is_empty() {
            return Err("state_dir is empty".to_string());
        }
        if config.inbox.trim().is_empty() {
            return Err("inbox is empty".to_string());
        }
        let alias = if config.alias.trim().is_empty() {
            "rustyfiles".to_string()
        } else {
            config.alias.clone()
        };
        let inbox = PathBuf::from(&config.inbox);
        std::fs::create_dir_all(&inbox).map_err(|err| format!("cannot make {}: {err}", inbox.display()))?;
        let (cert, key, fingerprint) = load_identity(Path::new(&config.state_dir))?;
        let server_config = Arc::new(make_server_config(&cert, &key)?);
        let bind_ip = if config.local_only { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let listener_socket = match TcpListener::bind((bind_ip, config.port)) {
            Ok(socket) => socket,
            Err(err) => {
                if config.port == MULTICAST_PORT {
                    TcpListener::bind((bind_ip, 0))
                        .map_err(|fallback_err| format!("cannot bind port {} ({err}) or an ephemeral port ({fallback_err})", config.port))?
                } else {
                    return Err(format!("cannot bind port {}: {err}", config.port));
                }
            }
        };
        let port = listener_socket
            .local_addr()
            .map_err(|err| err.to_string())?
            .port();
        let inner = Arc::new(Inner {
            alias,
            device_model: config.device_model.clone(),
            device_type: config.device_type.clone(),
            pin: config.pin.clone(),
            inbox,
            cert,
            key,
            fingerprint,
            port,
            server_config,
            listener,
            peers: Mutex::new(HashMap::new()),
            visible: AtomicBool::new(true),
            running: AtomicBool::new(true),
            stopped: AtomicBool::new(false),
            next_seq: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            receive_slot: Mutex::new(ReceiveSlot::Idle),
            outgoing: Mutex::new(HashMap::new()),
            discovery_enabled: config.discovery && !config.local_only,
            udp: Mutex::new(None),
            discovery_bound: AtomicBool::new(false),
            discovery_gen: AtomicU64::new(0),
            active_conns: AtomicU64::new(0),
            last_register: Mutex::new(HashMap::new()),
        });
        {
            let inner = inner.clone();
            std::thread::spawn(move || serve_loop(inner, listener_socket));
        }
        inner.ensure_discovery();
        inner.announce_burst();
        {
            let inner = inner.clone();
            std::thread::spawn(move || inner.periodic_loop());
        }
        Ok(Arc::new(Engine { inner }))
    }

    #[allow(dead_code)]
    pub(crate) fn peers(&self) -> Vec<LsPeer> {
        self.inner.peers_vec()
    }

    #[allow(dead_code)]
    pub(crate) fn add_peer(&self, peer: LsPeer) {
        self.inner.upsert_peer(peer, true);
    }

    pub(crate) fn refresh(&self) {
        self.inner.ensure_discovery();
        self.inner.announce_burst();
    }

    pub(crate) fn set_visible(&self, visible: bool) {
        self.inner.visible.store(visible, Ordering::SeqCst);
        if visible {
            self.inner.ensure_discovery();
            self.inner.announce_burst();
        }
    }

    pub(crate) fn send(&self, fingerprint: String, paths: Vec<String>) -> Result<u64, String> {
        let peer = self
            .lookup_peer(&fingerprint)
            .ok_or_else(|| format!("Peer {fingerprint} is not known"))?;
        if paths.is_empty() {
            return Err("no files to send".to_string());
        }
        let transfer = self.inner.next_id();
        let cancel = Arc::new(AtomicBool::new(false));
        lock(&self.inner.outgoing).insert(transfer, cancel.clone());
        let inner = self.inner.clone();
        std::thread::spawn(move || {
            let mut files: Vec<OutgoingFile> = Vec::new();
            let collected = paths.iter().try_for_each(|path| collect_outgoing(Path::new(path), &mut files));
            match collected {
                Ok(()) if !files.is_empty() => run_send(inner, transfer, peer, files, cancel),
                Ok(()) => {
                    lock(&inner.outgoing).remove(&transfer);
                    inner.call_finished(transfer, error_result("nothing to send (an empty folder cannot travel over LocalSend)".to_string()));
                }
                Err(err) => {
                    lock(&inner.outgoing).remove(&transfer);
                    inner.call_finished(transfer, error_result(err));
                }
            }
        });
        Ok(transfer)
    }

    pub(crate) fn send_text(&self, fingerprint: String, text: String) -> Result<u64, String> {
        let peer = self
            .lookup_peer(&fingerprint)
            .ok_or_else(|| format!("Peer {fingerprint} is not known"))?;
        if text.is_empty() {
            return Err("text is empty".to_string());
        }
        if text.len() > PREVIEW_CAP {
            return Err("text is too long for a LocalSend message".to_string());
        }
        let size = text.len() as u64;
        let files = vec![OutgoingFile {
            id: uuid_string(),
            name: "message.txt".to_string(),
            size,
            file_type: "text/plain".to_string(),
            sha256: None,
            preview: Some(text.clone()),
            source: OutSource::Bytes(text.into_bytes()),
        }];
        Ok(spawn_send(&self.inner, peer, files))
    }

    pub(crate) fn accept(&self, offer_id: u64, dest_dir: Option<PathBuf>) {
        let slot = lock(&self.inner.pending).get(&offer_id).cloned();
        if let Some(slot) = slot {
            slot.decide(Decision::Accept(dest_dir));
        }
    }

    pub(crate) fn reject(&self, offer_id: u64) {
        let slot = lock(&self.inner.pending).get(&offer_id).cloned();
        if let Some(slot) = slot {
            slot.decide(Decision::Reject);
        }
    }

    pub(crate) fn cancel(&self, transfer: u64) {
        let outgoing = lock(&self.inner.outgoing).get(&transfer).cloned();
        if let Some(flag) = outgoing {
            flag.store(true, Ordering::SeqCst);
            return;
        }
        let pending = lock(&self.inner.pending).get(&transfer).cloned();
        if let Some(slot) = pending {
            slot.decide(Decision::Reject);
            return;
        }
        let session = {
            let slot = lock(&self.inner.receive_slot);
            match &*slot {
                ReceiveSlot::Active(session) if session.transfer == transfer => Some(session.clone()),
                _ => None,
            }
        };
        if let Some(session) = session {
            session.cancelled.store(true, Ordering::SeqCst);
            self.inner.finish_session(&session, cancelled_result());
        }
    }

    pub(crate) fn stop(&self) {
        if self.inner.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.inner.running.store(false, Ordering::SeqCst);
        self.inner.visible.store(false, Ordering::SeqCst);
        let pending: Vec<Arc<OfferSlot>> = lock(&self.inner.pending).values().cloned().collect();
        for slot in pending {
            slot.decide(Decision::Reject);
        }
        let session = {
            let slot = lock(&self.inner.receive_slot);
            match &*slot {
                ReceiveSlot::Active(session) => Some(session.clone()),
                _ => None,
            }
        };
        if let Some(session) = session {
            session.cancelled.store(true, Ordering::SeqCst);
            self.inner.finish_session(&session, cancelled_result());
        }
        let address = SocketAddr::from(([127, 0, 0, 1], self.inner.port));
        let _ = TcpStream::connect_timeout(&address, Duration::from_millis(500));
    }

    #[allow(dead_code)]
    pub(crate) fn port(&self) -> u16 {
        self.inner.port
    }

    #[allow(dead_code)]
    pub(crate) fn fingerprint(&self) -> String {
        self.inner.fingerprint.clone()
    }

    fn lookup_peer(&self, fingerprint: &str) -> Option<LsPeer> {
        let key = peer_key(fingerprint);
        lock(&self.inner.peers).get(&key).map(|entry| entry.peer.clone())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;

    #[derive(Clone, Copy, PartialEq)]
    enum Auto {
        Accept,
        Reject,
        Manual,
    }

    #[derive(Default)]
    struct TestState {
        peers: Vec<LsPeer>,
        offers: Vec<LsOffer>,
        progress: Vec<(u64, u64, u64)>,
        finished: Vec<(u64, LsResult)>,
        texts: Vec<(String, String, String)>,
    }

    struct TestListener {
        state: Mutex<TestState>,
        auto: Auto,
        server: Mutex<Option<Weak<Engine>>>,
    }

    impl TestListener {
        fn new(auto: Auto) -> Arc<TestListener> {
            Arc::new(TestListener {
                state: Mutex::new(TestState::default()),
                auto,
                server: Mutex::new(None),
            })
        }

        fn attach(&self, server: &Arc<Engine>) {
            *lock(&self.server) = Some(Arc::downgrade(server));
        }
    }

    impl LsListener for TestListener {
        fn peers_changed(&self, peers: Vec<LsPeer>) {
            lock(&self.state).peers = peers;
        }

        fn offer(&self, offer: LsOffer) {
            let id = offer.id;
            lock(&self.state).offers.push(offer);
            let server = lock(&self.server).clone().and_then(|weak| weak.upgrade());
            if let Some(server) = server {
                match self.auto {
                    Auto::Accept => server.accept(id, None),
                    Auto::Reject => server.reject(id),
                    Auto::Manual => {}
                }
            }
        }

        fn progress(&self, transfer: u64, done: u64, total: u64) {
            lock(&self.state).progress.push((transfer, done, total));
        }

        fn finished(&self, transfer: u64, result: LsResult) {
            lock(&self.state).finished.push((transfer, result));
        }

        fn text_received(&self, from_fingerprint: String, from_name: String, text: String) {
            lock(&self.state).texts.push((from_fingerprint, from_name, text));
        }
    }

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    fn temp_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "ferry-localsend-{label}-{}-{}-{nanos}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn make_instance(root: &Path, alias: &str, auto: Auto) -> (Arc<Engine>, Arc<TestListener>) {
        make_instance_pin(root, alias, auto, "")
    }

    fn make_instance_pin(root: &Path, alias: &str, auto: Auto, pin: &str) -> (Arc<Engine>, Arc<TestListener>) {
        let listener = TestListener::new(auto);
        let server = Engine::start(
            LsConfig {
                alias: alias.to_string(),
                device_model: "Test Phone".to_string(),
                device_type: "mobile".to_string(),
                state_dir: root.join("state").to_string_lossy().into_owned(),
                inbox: root.join("inbox").to_string_lossy().into_owned(),
                port: 0,
                discovery: false,
                pin: pin.to_string(),
                local_only: true,
            },
            listener.clone(),
        )
        .unwrap();
        listener.attach(&server);
        (server, listener)
    }

    fn peer_of(server: &Arc<Engine>, alias: &str) -> LsPeer {
        LsPeer {
            fingerprint: server.fingerprint(),
            alias: alias.to_string(),
            device_model: Some("Test Phone".to_string()),
            device_type: Some("mobile".to_string()),
            ip: "127.0.0.1".to_string(),
            port: server.port(),
            protocol: "https".to_string(),
        }
    }

    fn wait_until<F: Fn() -> bool>(what: &str, check: F) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if check() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for {what}");
    }

    fn finished_for(listener: &Arc<TestListener>, transfer: u64) -> Option<LsResult> {
        lock(&listener.state)
            .finished
            .iter()
            .find(|(id, _)| *id == transfer)
            .map(|(_, result)| result.clone())
    }

    #[test]
    fn discovery_and_info_json_shape() {
        let announce = info_value("Ferry Phone", "Galaxy S25", "mobile", "abc123", 53317, Some(true));
        assert_eq!(announce["alias"], json!("Ferry Phone"));
        assert_eq!(announce["version"], json!("2.0"));
        assert_eq!(announce["deviceModel"], json!("Galaxy S25"));
        assert_eq!(announce["deviceType"], json!("mobile"));
        assert_eq!(announce["fingerprint"], json!("ABC123"));
        assert_eq!(announce["port"], json!(53317));
        assert_eq!(announce["protocol"], json!("https"));
        assert_eq!(announce["download"], json!(false));
        assert_eq!(announce["announce"], json!(true));
        let info = info_value("Ferry Phone", "Galaxy S25", "mobile", "abc123", 53317, None);
        assert!(info.get("announce").is_none());
        let files = vec![OutgoingFile {
            id: "file-1".to_string(),
            name: "hello.txt".to_string(),
            size: 5,
            file_type: "text/plain".to_string(),
            sha256: Some("deadbeef".to_string()),
            preview: None,
            source: OutSource::Bytes(b"hello".to_vec()),
        }];
        let prepare = prepare_value(info, &files);
        assert_eq!(prepare["info"]["alias"], json!("Ferry Phone"));
        assert_eq!(prepare["files"]["file-1"]["id"], json!("file-1"));
        assert_eq!(prepare["files"]["file-1"]["fileName"], json!("hello.txt"));
        assert_eq!(prepare["files"]["file-1"]["size"], json!(5));
        assert_eq!(prepare["files"]["file-1"]["fileType"], json!("text/plain"));
        assert_eq!(prepare["files"]["file-1"]["sha256"], json!("deadbeef"));
        assert_eq!(prepare["files"]["file-1"]["preview"], Value::Null);
        assert_eq!(prepare["files"]["file-1"]["metadata"], Value::Null);
    }

    #[test]
    fn peer_identity_ignores_fingerprint_case() {
        assert_eq!(peer_key("AB12cd"), peer_key("ab12CD"));
        assert_eq!(ANNOUNCE_BURST_MS, [0, 100, 500, 2000]);
    }

    #[test]
    fn own_device_is_never_listed() {
        let root = temp_root("self");
        let (engine, _) = make_instance(&root, "HOME", Auto::Manual);
        let mut peer = peer_of(&engine, "HOME");
        peer.fingerprint = engine.fingerprint().to_ascii_uppercase();
        peer.ip = "192.0.2.10".to_string();
        engine.inner.upsert_peer(peer.clone(), false);
        peer.fingerprint = "f".repeat(64);
        peer.ip = "127.0.0.1".to_string();
        engine.inner.upsert_peer(peer.clone(), false);
        assert!(engine.peers().is_empty());
        peer.ip = "192.0.2.11".to_string();
        engine.inner.upsert_peer(peer, false);
        assert_eq!(engine.peers().len(), 1);
        engine.stop();
        drop(engine);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_blocks_traversal() {
        assert_eq!(sanitize_file_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_file_name("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_file_name(".."), "file");
        assert_eq!(sanitize_file_name("normal name.pdf"), "normal name.pdf");
    }

    #[test]
    fn identity_is_reused_from_state_dir() {
        let root = temp_root("identity");
        let (first, _) = make_instance(&root, "First", Auto::Manual);
        let fingerprint = first.fingerprint();
        assert_eq!(fingerprint.len(), 64);
        first.stop();
        drop(first);
        let (second, _) = make_instance(&root, "Second", Auto::Manual);
        assert_eq!(second.fingerprint(), fingerprint);
        second.stop();
        drop(second);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_file_transfer() {
        let sender_root = temp_root("sender");
        let receiver_root = temp_root("receiver");
        let (sender, sender_listener) = make_instance(&sender_root, "Sender", Auto::Manual);
        let (receiver, receiver_listener) = make_instance(&receiver_root, "Receiver", Auto::Accept);
        sender.add_peer(peer_of(&receiver, "Receiver"));
        receiver.add_peer(peer_of(&sender, "Sender"));
        assert_eq!(sender.peers().len(), 1);
        let data: Vec<u8> = (0..200_000u32).map(|value| (value % 251) as u8).collect();
        let source = sender_root.join("hello.bin");
        std::fs::write(&source, &data).unwrap();
        let transfer = sender
            .send(
                receiver.fingerprint(),
                vec![source.to_string_lossy().into_owned()],
            )
            .unwrap();
        assert!(transfer >= ID_OFFSET);
        wait_until("sender finished", || finished_for(&sender_listener, transfer).is_some());
        let sender_result = finished_for(&sender_listener, transfer).unwrap();
        assert!(sender_result.ok, "sender error: {:?}", sender_result.error);
        wait_until("receiver finished", || !lock(&receiver_listener.state).finished.is_empty());
        let (receiver_transfer, receiver_result) = lock(&receiver_listener.state).finished[0].clone();
        assert!(receiver_transfer >= ID_OFFSET);
        assert!(receiver_result.ok, "receiver error: {:?}", receiver_result.error);
        assert_eq!(receiver_result.paths, vec![receiver_root.join("inbox").join("hello.bin").to_string_lossy().into_owned()]);
        let received = std::fs::read(&receiver_result.paths[0]).unwrap();
        assert_eq!(received, data);
        let offers = lock(&receiver_listener.state).offers.clone();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].names, vec!["hello.bin".to_string()]);
        assert_eq!(offers[0].file_count, 1);
        assert_eq!(offers[0].total_bytes, 200_000);
        assert_eq!(offers[0].from_name, "Sender");
        assert!(lock(&sender_listener.state)
            .progress
            .iter()
            .any(|(id, done, total)| *id == transfer && *done == 200_000 && *total == 200_000));
        assert!(lock(&receiver_listener.state)
            .progress
            .iter()
            .any(|(_, done, total)| *done == 200_000 && *total == 200_000));
        sender.stop();
        receiver.stop();
        drop(sender);
        drop(receiver);
        let _ = std::fs::remove_dir_all(&sender_root);
        let _ = std::fs::remove_dir_all(&receiver_root);
    }

    #[test]
    fn loopback_text_transfer() {
        let sender_root = temp_root("text-sender");
        let receiver_root = temp_root("text-receiver");
        let (sender, sender_listener) = make_instance(&sender_root, "Sender", Auto::Manual);
        let (receiver, receiver_listener) = make_instance(&receiver_root, "Receiver", Auto::Accept);
        sender.add_peer(peer_of(&receiver, "Receiver"));
        receiver.add_peer(peer_of(&sender, "Sender"));
        let transfer = sender.send_text(receiver.fingerprint(), "hello from Ferry".to_string()).unwrap();
        wait_until("sender finished", || finished_for(&sender_listener, transfer).is_some());
        let sender_result = finished_for(&sender_listener, transfer).unwrap();
        assert!(sender_result.ok, "sender error: {:?}", sender_result.error);
        wait_until("text received", || !lock(&receiver_listener.state).texts.is_empty());
        let texts = lock(&receiver_listener.state).texts.clone();
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].0, sender.fingerprint());
        assert_eq!(texts[0].1, "Sender");
        assert_eq!(texts[0].2, "hello from Ferry");
        let offers = lock(&receiver_listener.state).offers.clone();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].names, vec!["Text message".to_string()]);
        assert_eq!(offers[0].text, Some("hello from Ferry".to_string()));
        sender.stop();
        receiver.stop();
        drop(sender);
        drop(receiver);
        let _ = std::fs::remove_dir_all(&sender_root);
        let _ = std::fs::remove_dir_all(&receiver_root);
    }

    #[test]
    fn loopback_reject() {
        let sender_root = temp_root("reject-sender");
        let receiver_root = temp_root("reject-receiver");
        let (sender, sender_listener) = make_instance(&sender_root, "Sender", Auto::Manual);
        let (receiver, receiver_listener) = make_instance(&receiver_root, "Receiver", Auto::Reject);
        sender.add_peer(peer_of(&receiver, "Receiver"));
        receiver.add_peer(peer_of(&sender, "Sender"));
        let source = sender_root.join("nope.txt");
        std::fs::write(&source, b"nope").unwrap();
        let transfer = sender
            .send(
                receiver.fingerprint(),
                vec![source.to_string_lossy().into_owned()],
            )
            .unwrap();
        wait_until("sender finished", || finished_for(&sender_listener, transfer).is_some());
        let sender_result = finished_for(&sender_listener, transfer).unwrap();
        assert!(!sender_result.ok);
        assert!(!sender_result.cancelled);
        assert!(sender_result.error.unwrap_or_default().contains("Rejected"));
        wait_until("receiver finished", || !lock(&receiver_listener.state).finished.is_empty());
        let receiver_result = lock(&receiver_listener.state).finished[0].1.clone();
        assert!(!receiver_result.ok);
        assert!(receiver_result.cancelled);
        sender.stop();
        receiver.stop();
        drop(sender);
        drop(receiver);
        let _ = std::fs::remove_dir_all(&sender_root);
        let _ = std::fs::remove_dir_all(&receiver_root);
    }

    #[test]
    fn sanitize_rel_path_keeps_folders_and_drops_traversal() {
        assert_eq!(sanitize_rel_path("trip/day 1/photo.jpg"), "trip/day 1/photo.jpg");
        assert_eq!(sanitize_rel_path("../../etc/passwd"), "etc/passwd");
        assert_eq!(sanitize_rel_path("..\\..\\evil.exe"), "evil.exe");
        assert_eq!(sanitize_rel_path("a/./b//c.txt"), "a/b/c.txt");
        assert_eq!(sanitize_rel_path(".."), "file");
    }

    #[test]
    #[cfg(unix)]
    fn a_link_in_the_destination_is_seen() {
        let root = temp_root("link-check");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        assert!(!symlink_below(&root, &root.join("real").join("sub")));
        assert!(symlink_below(&root, &root.join("link").join("sub")));
        assert!(symlink_below(&root, Path::new("/elsewhere")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_folder_transfer_keeps_its_shape() {
        let sender_root = temp_root("folder-sender");
        let receiver_root = temp_root("folder-receiver");
        let (sender, sender_listener) = make_instance(&sender_root, "Sender", Auto::Manual);
        let (receiver, receiver_listener) = make_instance(&receiver_root, "Receiver", Auto::Accept);
        sender.add_peer(peer_of(&receiver, "Receiver"));
        let folder = sender_root.join("trip");
        std::fs::create_dir_all(folder.join("day1")).unwrap();
        std::fs::write(folder.join("notes.txt"), b"notes").unwrap();
        std::fs::write(folder.join("day1").join("photo.jpg"), b"jpeg").unwrap();
        let transfer = sender.send(receiver.fingerprint(), vec![folder.to_string_lossy().into_owned()]).unwrap();
        wait_until("sender finished", || finished_for(&sender_listener, transfer).is_some());
        assert!(finished_for(&sender_listener, transfer).unwrap().ok);
        wait_until("receiver finished", || !lock(&receiver_listener.state).finished.is_empty());
        let (_, result) = lock(&receiver_listener.state).finished[0].clone();
        assert!(result.ok, "receiver error: {:?}", result.error);
        let inbox = receiver_root.join("inbox");
        assert_eq!(std::fs::read(inbox.join("trip").join("notes.txt")).unwrap(), b"notes");
        assert_eq!(std::fs::read(inbox.join("trip").join("day1").join("photo.jpg")).unwrap(), b"jpeg");
        let offers = lock(&receiver_listener.state).offers.clone();
        assert_eq!(offers[0].names, vec!["trip".to_string()]);
        assert_eq!(offers[0].file_count, 2);
        sender.stop();
        receiver.stop();
        let _ = std::fs::remove_dir_all(&sender_root);
        let _ = std::fs::remove_dir_all(&receiver_root);
    }

    #[test]
    fn a_pin_is_required_when_one_is_set() {
        let sender_root = temp_root("pin-sender");
        let receiver_root = temp_root("pin-receiver");
        let (sender, sender_listener) = make_instance(&sender_root, "Sender", Auto::Manual);
        let (receiver, receiver_listener) = make_instance_pin(&receiver_root, "Receiver", Auto::Accept, "123456");
        sender.add_peer(peer_of(&receiver, "Receiver"));
        let source = sender_root.join("secret.txt");
        std::fs::write(&source, b"secret").unwrap();
        let transfer = sender.send(receiver.fingerprint(), vec![source.to_string_lossy().into_owned()]).unwrap();
        wait_until("sender finished", || finished_for(&sender_listener, transfer).is_some());
        let result = finished_for(&sender_listener, transfer).unwrap();
        assert!(!result.ok);
        assert!(result.error.unwrap_or_default().contains("PIN"));
        assert!(lock(&receiver_listener.state).offers.is_empty(), "the offer was asked despite the PIN");
        sender.stop();
        receiver.stop();
        let _ = std::fs::remove_dir_all(&sender_root);
        let _ = std::fs::remove_dir_all(&receiver_root);
    }
}
