//! Drives on Linux (issue 2): what the sidebar, This PC and the drive menus show.
//!
//! Read straight from the kernel and udev, no program started and no D-Bus round trip, so the list is
//! there at once and the 3-second poll of `drive_mask` costs a few hundred microseconds:
//! - `/sys/class/block`: every partition (and every whole disk with a file system on it), its size,
//!   whether its disk is removable or spinning;
//! - `/run/udev/data/b<major>:<minor>`: the file system, its label and UUID, the bus, the model;
//! - `/proc/self/mountinfo`: where each one is mounted, and the network and FUSE mounts.
//!
//! The app names drives by a letter (Windows' `C:`); here the root file system is `C` and the rest get
//! `D`, `E`… in a stable order (internal before removable, then by device name), so a hidden drive stays
//! hidden across restarts. A partition that is not mounted is listed at the place udisks2 will mount it
//! (`/run/media/$USER/<label or UUID>`); opening it mounts it there through `udisksctl` (a password
//! prompt from the polkit agent for an internal disk). Eject unmounts, and powers a USB disk off.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::drives::{Drive, DriveKind};

#[derive(Debug, Clone, Default)]
pub struct Volume {
    /// `sda1`, `nvme0n1p2`, `dm-0`; empty for a network mount
    pub dev: String,
    pub disk: String,
    pub mount: Option<PathBuf>,
    pub fs: String,
    pub label: String,
    pub uuid: String,
    pub size: u64,
    pub removable: bool,
    pub rotational: bool,
    pub usb: bool,
    pub model: String,
    pub network: bool,
    pub source: String,
}

impl Volume {
    /// Where it is mounted, or its block device path (`/dev/<dev>`) while unmounted
    /// (as GIO/UDisks2 identify unmounted volumes, avoiding collisions when two volumes
    /// share the same label or UUID).
    pub fn root(&self) -> PathBuf {
        if let Some(m) = &self.mount {
            return m.clone();
        }
        if !self.source.is_empty() {
            return PathBuf::from(&self.source);
        }
        PathBuf::from("/dev").join(&self.dev)
    }
}

/// Mount points of the system itself: shown through the root entry (or Home), not as drives of their own.
const SYSTEM_MOUNTS: &[&str] = &["/boot", "/boot/efi", "/efi", "/home", "/var", "/usr", "/tmp", "/srv", "/opt", "/root", "/nix", "/gnu", "/recovery"];
/// File systems that are not for files (or are only the container of one).
const NOT_FILES: &[&str] = &["swap", "crypto_LUKS", "LVM2_member", "linux_raid_member", "zfs_member", "bcache", "ddf_raid_member", "isw_raid_member", "BitLocker"];
const NETWORK_FS: &[&str] = &["nfs", "nfs4", "cifs", "smb3", "smbfs", "fuse.sshfs", "fuse.rclone", "davfs", "fuse.davfs2", "9p", "virtiofs", "afpfs", "fuse.s3fs"];
/// User-space FUSE file systems used to mount phones and cameras (Android MTP, PTP, iOS).
const REMOVABLE_FUSE_FS: &[&str] = &[
    "fuse.aft-mtp-mount",
    "fuse.android-file-transfer",
    "fuse.simple-mtpfs",
    "fuse.jmtpfs",
    "fuse.mtpfs",
    "fuse.mtp",
    "fuse.go-mtpfs",
    "go-mtpfs",
    "fuse.ifuse",
    "fuse.gphotofs",
];

fn is_removable_fuse_mount(m: &Mount) -> bool {
    if NETWORK_FS.contains(&m.fstype.as_str()) {
        return false;
    }
    let fs = m.fstype.to_ascii_lowercase();
    if REMOVABLE_FUSE_FS.contains(&fs.as_str()) {
        return true;
    }
    let src = m.source.to_ascii_lowercase();
    let is_fuse = fs == "fuse" || fs == "fuse3" || fs.starts_with("fuse.");
    if !is_fuse {
        return false;
    }
    if src.contains("aft-mtp")
        || src.contains("simple-mtp")
        || src.contains("jmtpfs")
        || src.contains("mtpfs")
        || src.contains("ifuse")
        || fs.contains("mtp")
    {
        return true;
    }
    // Generic FUSE3 mounts placed directly under /media/<Device> (e.g. aft-mtp-mount reporting fstype=fuse3).
    m.point.starts_with("/media") && m.point != Path::new("/media")
}

/// Readable label for a GVfs MTP/PTP directory (`mtp:host=Vendor_Model_Serial` -> `Vendor Model`).
fn gvfs_device_label(dir_name: &str) -> Option<String> {
    let rest = dir_name
        .strip_prefix("mtp:host=")
        .or_else(|| dir_name.strip_prefix("gphoto2:host="))?;
    let host = rest.split(',').next().unwrap_or(rest);
    if host.is_empty() {
        return None;
    }
    // Unescape %xx percent encoding used by GVfs mount names.
    let decoded = unescape_percent(host);
    // Drop trailing USB bus/serial token when GVfs appends `_<hex/alnum serial>` or `[usb:...]`.
    let clean = decoded.split('[').next().unwrap_or(&decoded).trim_end_matches('_');
    let parts: Vec<&str> = clean.split('_').filter(|s| !s.is_empty()).collect();
    let label = if parts.len() >= 3
        && parts.last().is_some_and(|last| last.len() >= 6 && last.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        parts[..parts.len() - 1].join(" ")
    } else if !parts.is_empty() {
        parts.join(" ")
    } else {
        clean.to_string()
    };
    let label = label.trim().to_string();
    (!label.is_empty()).then_some(label)
}

fn unescape_percent(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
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

/// The phones and cameras GVfs has connected, as they were last read. Every call on GVfs's folder waits for the phone, and one
/// that stopped answering (a bad cable, a locked screen) held it for minutes. The drives are looked at on the interface thread,
/// so the window froze with it. Only a thread of its own touches that folder; everyone else gets the last answer.
#[derive(Default)]
struct Phones {
    /// each with its free and total space, which has to be asked of the phone too
    found: Vec<(Volume, Option<(u64, u64)>)>,
    asked: bool,
    reading: bool,
}

static PHONES: parking_lot::Mutex<Phones> = parking_lot::const_mutex(Phones { found: Vec::new(), asked: false, reading: false });

/// Starts `read` on a thread of its own, unless the one before is still waiting for its phone: a phone that does not answer
/// holds one thread, however often the drives are looked at.
fn read_phones(phones: &'static parking_lot::Mutex<Phones>, read: impl FnOnce() -> Vec<(Volume, Option<(u64, u64)>)> + Send + 'static) {
    {
        let mut p = phones.lock();
        if p.reading {
            return;
        }
        p.asked = true;
        p.reading = true;
    }
    let started = std::thread::Builder::new().name("rf-phones".into()).spawn(move || {
        let found = read();
        let mut p = phones.lock();
        p.found = found;
        p.reading = false;
    });
    if started.is_err() {
        phones.lock().reading = false;
    }
}

fn look_for_phones() {
    let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") else { return };
    read_phones(&PHONES, move || {
        let volumes = gvfs_removable_volumes(&PathBuf::from(runtime_dir).join("gvfs"));
        volumes
            .into_iter()
            .map(|v| {
                let space = v.mount.as_deref().and_then(free_and_total);
                (v, space)
            })
            .collect()
    });
}

fn gvfs_removable_volumes(gvfs_root: &Path) -> Vec<Volume> {
    let Ok(rd) = std::fs::read_dir(gvfs_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(label) = gvfs_device_label(&name) else {
            continue;
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let fs = if name.starts_with("gphoto2:") { "PTP" } else { "MTP" };
        out.push(Volume {
            mount: Some(path),
            fs: fs.to_string(),
            label,
            removable: true,
            usb: true,
            network: false,
            source: name,
            ..Default::default()
        });
    }
    out
}

fn removable_fuse_volumes(mounts: &[Mount], existing: &[Volume]) -> Vec<Volume> {
    let mut out = Vec::new();
    for m in mounts {
        if !is_removable_fuse_mount(m) {
            continue;
        }
        if existing.iter().any(|v| v.mount.as_deref() == Some(m.point.as_path())) {
            continue;
        }
        let label = m
            .point
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "MTP".to_string());
        let fs = if m.fstype.to_ascii_lowercase().contains("mtp") || m.source.to_ascii_lowercase().contains("mtp") {
            "MTP".to_string()
        } else {
            m.fstype.clone()
        };
        out.push(Volume {
            mount: Some(m.point.clone()),
            fs,
            label,
            removable: true,
            usb: true,
            network: false,
            source: m.source.clone(),
            ..Default::default()
        });
    }
    out
}
/// The EFI system partition and Microsoft's reserved one, by GPT type.
const HIDDEN_PART_TYPES: &[&str] = &["c12a7328-f81f-11d2-ba4b-00a0c93ec93b", "e3c9e316-0b5c-4db8-817d-f92df00215ae", "de94bba4-06d1-4d40-a16a-bfd50179d6ac", "21686148-6449-6e6f-744e-656564454649"];

fn read(p: impl AsRef<Path>) -> String {
    std::fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// mountinfo escapes space, tab, newline and backslash as `\040` and so on.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            out.push(((b[i + 1] - b'0') << 6) | ((b[i + 2] - b'0') << 3) | (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// udev's `\x20` escapes in `ID_FS_LABEL_ENC`.
fn unescape_udev(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
            if b[i + 2].is_ascii_hexdigit()
                && b[i + 3].is_ascii_hexdigit()
                && let Ok(v) = u8::from_str_radix(&s[i + 2..i + 4], 16)
            {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub struct Mount {
    pub majmin: String,
    pub point: PathBuf,
    pub fstype: String,
    pub source: String,
}

pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let (left, right) = l.split_once(" - ")?;
            let f: Vec<&str> = left.split(' ').collect();
            let r: Vec<&str> = right.split(' ').collect();
            Some(Mount { majmin: f.get(2)?.to_string(), point: PathBuf::from(unescape(f.get(4)?)), fstype: r.first()?.to_string(), source: unescape(r.get(1).unwrap_or(&"")) })
        })
        .collect()
}

fn udev(majmin: &str) -> HashMap<String, String> {
    read(format!("/run/udev/data/b{majmin}"))
        .lines()
        .filter_map(|l| l.strip_prefix("E:")?.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// Every volume there is now (mounted or not), in letter order.
pub fn scan() -> Vec<Volume> {
    let mounts = parse_mountinfo(&read("/proc/self/mountinfo"));
    // A mount is matched to its device by number, or by the device it names: a btrfs subvolume has a number of its own (0:NN)
    // that no block device has, so a btrfs root was found by its source only.
    let mut by_dev: HashMap<String, Vec<&Mount>> = HashMap::new();
    let mut by_source: HashMap<String, Vec<&Mount>> = HashMap::new();
    for m in &mounts {
        by_dev.entry(m.majmin.clone()).or_default().push(m);
        if m.source.starts_with("/dev/") {
            let name = std::fs::canonicalize(&m.source).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            if let Some(name) = name {
                by_source.entry(name).or_default().push(m);
            }
        }
    }
    let mut out = Vec::new();
    let mut entries: Vec<String> = std::fs::read_dir("/sys/class/block").map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    entries.sort();
    for dev in entries {
        // snaps and AppImages (loop), memory (ram, zram) and floppies are no drives to show
        if ["loop", "ram", "zram", "fd"].iter().any(|p| dev.starts_with(p)) {
            continue;
        }
        let sys = PathBuf::from("/sys/class/block").join(&dev);
        let majmin = read(sys.join("dev"));
        if majmin.is_empty() {
            continue;
        }
        let props = udev(&majmin);
        let fs = props.get("ID_FS_TYPE").cloned().unwrap_or_default();
        let is_part = sys.join("partition").exists();
        // a whole disk counts only when it carries a file system itself (a USB stick without a partition table, a CD)
        if fs.is_empty() || NOT_FILES.contains(&fs.as_str()) {
            continue;
        }
        if props.get("ID_PART_ENTRY_TYPE").is_some_and(|t| HIDDEN_PART_TYPES.contains(&t.to_ascii_lowercase().as_str())) {
            continue;
        }
        // the disk the partition is on (for removable, spinning, the model)
        let disk = if is_part {
            std::fs::canonicalize(&sys).ok().and_then(|p| p.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned())).unwrap_or_else(|| dev.clone())
        } else {
            dev.clone()
        };
        let dsys = PathBuf::from("/sys/block").join(&disk);
        let dprops = if disk != dev { udev(&read(dsys.join("dev"))) } else { props.clone() };
        let bus = props.get("ID_BUS").or(dprops.get("ID_BUS")).cloned().unwrap_or_default();
        let mut mounts_here = by_dev.get(&majmin).cloned().unwrap_or_default();
        for m in by_source.get(&dev).into_iter().flatten() {
            if !mounts_here.iter().any(|h| h.point == m.point) {
                mounts_here.push(m);
            }
        }
        // the shortest mount point is the one to show (a bind mount or a btrfs subvolume mounted again is the same drive)
        let mount = mounts_here.iter().map(|m| m.point.clone()).min_by_key(|p| p.as_os_str().len());
        let system_only = !mounts_here.is_empty() && mounts_here.iter().all(|m| m.point != Path::new("/") && SYSTEM_MOUNTS.iter().any(|s| m.point == Path::new(s)));
        if system_only {
            continue;
        }
        let mount = if mounts_here.iter().any(|m| m.point == Path::new("/")) { Some(PathBuf::from("/")) } else { mount };
        let label = props.get("ID_FS_LABEL_ENC").map(|l| unescape_udev(l)).or_else(|| props.get("ID_FS_LABEL").cloned()).unwrap_or_default();
        out.push(Volume {
            dev: dev.clone(),
            disk: disk.clone(),
            mount,
            fs,
            label,
            uuid: props.get("ID_FS_UUID").cloned().unwrap_or_default(),
            size: read(sys.join("size")).parse::<u64>().unwrap_or(0) * 512,
            removable: read(dsys.join("removable")) == "1" || bus == "usb" || dev.starts_with("mmcblk") || dev.starts_with("sr"),
            rotational: read(dsys.join("queue/rotational")) == "1",
            usb: bus == "usb",
            model: dprops.get("ID_MODEL").map(|m| m.replace('_', " ")).unwrap_or_default(),
            network: false,
            source: format!("/dev/{dev}"),
        });
    }
    // the system's own disk is always there, even where the block devices say nothing of it (a container, an overlay root, no
    // udev database)
    if !out.iter().any(|v| v.mount.as_deref() == Some(Path::new("/"))) {
        let root = mounts.iter().rev().find(|m| m.point == Path::new("/"));
        out.push(Volume {
            mount: Some(PathBuf::from("/")),
            fs: root.map(|m| m.fstype.clone()).unwrap_or_default(),
            source: root.map(|m| m.source.clone()).unwrap_or_default(),
            ..Default::default()
        });
    }
    for m in &mounts {
        if NETWORK_FS.contains(&m.fstype.as_str()) {
            out.push(Volume { mount: Some(m.point.clone()), fs: m.fstype.clone(), network: true, source: m.source.clone(), ..Default::default() });
        }
    }
    let fuse_devs = removable_fuse_volumes(&mounts, &out);
    out.extend(fuse_devs);
    // (`mask` keeps them up to date; this is for a caller that comes before its first look)
    if !PHONES.lock().asked {
        look_for_phones();
    }
    for (v, _) in &PHONES.lock().found {
        if !out.iter().any(|o| o.mount == v.mount) {
            out.push(v.clone());
        }
    }
    // the root first, then fixed, removable, network; stable within each
    out.sort_by_cached_key(|v| (v.mount.as_deref() != Some(Path::new("/")), v.network, v.removable, v.dev.clone(), v.mount.clone(), v.source.clone()));
    out
}

pub fn free_and_total(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(p.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0).then(|| (st.f_bavail as u64 * st.f_frsize as u64, st.f_blocks as u64 * st.f_frsize as u64))
}

/// [`free_and_total`], but a phone's space comes from the last reading (see [`Phones`]).
fn space_now(mount: &Path) -> Option<(u64, u64)> {
    let phone = PHONES.lock().found.iter().find(|(v, _)| v.mount.as_deref() == Some(mount)).map(|(_, space)| *space);
    phone.unwrap_or_else(|| free_and_total(mount))
}

fn letter_of(i: usize) -> char {
    // C for the root, then D… Z; past Z (very rare) the last letters repeat, which only merges their hide switch
    (b'C' + (i.min(23) as u8)) as char
}

fn human(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1000.0 { format!("{:.1} TB", gb / 1000.0) } else if gb >= 1.0 { format!("{gb:.0} GB") } else { format!("{:.0} MB", bytes as f64 / 1e6) }
}

fn network_mount_name(v: &Volume) -> Option<String> {
    let name = v.mount.as_ref()?.file_name()?.to_string_lossy().into_owned();
    (!name.is_empty()).then_some(name)
}

/// Network mounts show their mount folder name alone unless another network mount shares
/// that name, in which case the source is appended to tell them apart (as `pin_labels` does).
fn network_label(v: &Volume, volumes: &[Volume]) -> String {
    let Some(name) = network_mount_name(v) else {
        return v.source.clone();
    };
    let shared = volumes.iter().filter(|o| o.network && o.mount.as_ref().and_then(|m| m.file_name()).is_some_and(|n| n.to_string_lossy() == name)).take(2).count() > 1;
    if shared && !v.source.is_empty() {
        format!("{name} ({})", v.source)
    } else {
        name
    }
}

/// The volumes as the app's drives, with their letters.
pub fn drives() -> Vec<(Drive, Volume)> {
    let volumes = scan();
    let labels: Vec<String> = volumes
        .iter()
        .map(|v| {
            if v.mount.as_deref() == Some(Path::new("/")) {
                // no label of its own: the app shows the path ("/"), or names it in the user's language
                String::new()
            } else if !v.label.is_empty() {
                v.label.clone()
            } else if v.network {
                network_label(v, &volumes)
            } else if let Some(name) = v.mount.as_ref().and_then(|m| m.file_name()) {
                name.to_string_lossy().into_owned()
            } else if !v.model.is_empty() {
                format!("{} ({})", v.model, human(v.size))
            } else {
                human(v.size)
            }
        })
        .collect();
    volumes
        .into_iter()
        .zip(labels)
        .enumerate()
        .map(|(i, (v, label))| {
            let root = v.root();
            let (free, total) = match &v.mount {
                Some(m) => space_now(m).unwrap_or((0, v.size)),
                None => (0, v.size),
            };
            let kind = if v.network {
                DriveKind::Network
            } else if v.dev.starts_with("sr") {
                DriveKind::Optical
            } else if v.removable {
                DriveKind::Removable
            } else {
                DriveKind::Fixed
            };
            let d = Drive { root, letter: letter_of(i), label, kind, total, free, fs: v.fs.clone(), external: v.usb, no_media: v.mount.is_none() };
            (d, v)
        })
        .collect()
}

/// Cheap fingerprint for the 3-second poll: the letters there are (bits 0..26) and a hash of the mounts and block devices
/// (bits 26..32), so a mount or an unmount is noticed as well as a device coming or going.
pub fn mask() -> u32 {
    use std::hash::{Hash, Hasher};
    static LAST: parking_lot::Mutex<(u64, u32)> = parking_lot::Mutex::new((0, 0));
    let mut h = std::collections::hash_map::DefaultHasher::new();
    read("/proc/self/mountinfo").hash(&mut h);
    if let Ok(rd) = std::fs::read_dir("/sys/class/block") {
        let mut names: Vec<_> = rd.flatten().map(|e| e.file_name()).collect();
        names.sort();
        names.hash(&mut h);
    }
    // the phones as last read; what this look finds counts at the next one
    look_for_phones();
    let mut names: Vec<_> = PHONES.lock().found.iter().map(|(v, _)| v.source.clone()).collect();
    names.sort();
    names.hash(&mut h);
    let fingerprint = h.finish();
    let mut last = LAST.lock();
    // nothing changed: the full scan (udev files of every partition) is not done again (this runs on the UI thread)
    if last.0 == fingerprint && last.1 != 0 {
        return last.1;
    }
    let n = scan().len();
    let letters: u32 = (0..n).fold(0, |m, i| m | (1 << (letter_of(i) as u32 - 'A' as u32)));
    let m = letters | ((fingerprint as u32) & 0xFC00_0000);
    *last = (fingerprint, m);
    m
}

fn volume_of_letter(letter: char) -> Option<Volume> {
    drives().into_iter().find(|(d, _)| d.letter.eq_ignore_ascii_case(&letter)).map(|(_, v)| v)
}

fn udisksctl(args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("udisksctl").args(args).stdin(Stdio::null()).output().map_err(|e| anyhow::anyhow!("udisksctl: {e} (install udisks2)"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim())
    }
}

/// Mounts the unmounted volume identified by its block device path (`/dev/<dev>`).
/// Returns its real mount point once mounted, or `Ok(None)` if `path` is not a known block volume.
pub fn mount_for(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !path.starts_with("/dev/") {
        return Ok(None);
    }
    let Some(v) = scan().into_iter().find(|v| !v.network && !v.source.is_empty() && Path::new(&v.source) == path) else {
        return Ok(None);
    };
    if let Some(m) = v.mount {
        return Ok(Some(m));
    }
    let said = udisksctl(&["mount", "-b", &v.source])?;
    // "Mounted /dev/sdb1 at /run/media/user/LABEL"
    let at = said
        .trim()
        .rsplit_once(" at ")
        .map(|(_, p)| PathBuf::from(p.trim_end_matches('.')))
        .or_else(|| scan().into_iter().find(|o| o.source == v.source).and_then(|o| o.mount));
    Ok(at)
}

pub fn eject(letter: char) -> anyhow::Result<()> {
    let Some(v) = volume_of_letter(letter) else { anyhow::bail!("no such drive") };
    if v.mount.as_deref() == Some(Path::new("/")) {
        anyhow::bail!("the system drive cannot be ejected");
    }
    if v.network || v.dev.is_empty() {
        let point = v.mount.clone().unwrap_or_default();
        let is_gvfs = v.source.starts_with("mtp:") || v.source.starts_with("gphoto2:");
        let ok = if is_gvfs {
            Command::new("gio").args(["mount", "-u"]).arg(&point).status().is_ok_and(|s| s.success())
        } else {
            Command::new("fusermount3").arg("-u").arg(&point).status().is_ok_and(|s| s.success())
                || Command::new("fusermount").arg("-u").arg(&point).status().is_ok_and(|s| s.success())
                || Command::new("umount").arg(&point).status().is_ok_and(|s| s.success())
        };
        anyhow::ensure!(ok, "could not unmount {}", point.display());
        if !v.network && !is_gvfs && point.starts_with("/media") {
            let _ = std::fs::remove_dir(&point);
        }
        return Ok(());
    }
    if v.mount.is_some() {
        udisksctl(&["unmount", "-b", &v.source])?;
    }
    // a USB disk is switched off as well (safe to pull out); its other partitions must be unmounted first
    if v.removable && !v.dev.starts_with("sr") {
        let others: Vec<Volume> = scan().into_iter().filter(|o| o.disk == v.disk && o.mount.is_some()).collect();
        for o in others {
            udisksctl(&["unmount", "-b", &o.source])?;
        }
        let _ = udisksctl(&["power-off", "-b", &format!("/dev/{}", v.disk)]);
    } else if v.dev.starts_with("sr") {
        let _ = Command::new("eject").arg(&v.source).status();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_lines_are_read_with_their_escapes() {
        let t = "36 35 8:1 / /mnt/my\\040disk rw,relatime shared:1 - ext4 /dev/sda1 rw\n40 1 0:50 / /net rw - nfs4 nas:/share rw\n";
        let m = parse_mountinfo(t);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].point, PathBuf::from("/mnt/my disk"));
        assert_eq!((m[0].majmin.as_str(), m[0].fstype.as_str(), m[0].source.as_str()), ("8:1", "ext4", "/dev/sda1"));
        assert_eq!((m[1].fstype.as_str(), m[1].source.as_str()), ("nfs4", "nas:/share"));
    }

    #[test]
    fn a_phone_that_does_not_answer_keeps_nobody_waiting_and_holds_one_thread() {
        let phones: &'static parking_lot::Mutex<Phones> = Box::leak(Box::default());
        let phone = |name: &str| (Volume { source: name.into(), ..Default::default() }, Some((1, 2)));
        let names = || phones.lock().found.iter().map(|(v, _)| v.source.clone()).collect::<Vec<_>>();
        let settled = || {
            for _ in 0..500 {
                if !phones.lock().reading {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("the reading ends once the phone answers");
        };
        let first = phone("mtp:host=first");
        read_phones(phones, move || vec![first]);
        settled();
        assert_eq!(names(), ["mtp:host=first"]);

        let (answer, wait) = std::sync::mpsc::channel::<()>();
        let second = phone("mtp:host=second");
        read_phones(phones, move || {
            let _ = wait.recv();
            vec![second]
        });
        assert_eq!(names(), ["mtp:host=first"], "the last answer stays while the phone is silent");
        read_phones(phones, || unreachable!("a second reading starts while the first one waits"));
        answer.send(()).unwrap();
        settled();
        assert_eq!(names(), ["mtp:host=second"]);
    }

    #[test]
    fn udev_labels_are_unescaped() {
        assert_eq!(unescape_udev("My\\x20Disk"), "My Disk");
    }

    #[test]
    fn a_broken_escape_before_a_non_ascii_letter_is_kept_as_it_is() {
        assert_eq!(unescape_udev(r"\x1é"), r"\x1é");
        assert_eq!(unescape_udev(r"My\x20é"), "My é");
    }

    #[test]
    fn network_mounts_show_their_folder_name_and_only_disambiguate_duplicates() {
        let net = |mount: Option<&str>, source: &str| Volume {
            mount: mount.map(PathBuf::from),
            network: true,
            source: source.to_string(),
            ..Default::default()
        };
        let volumes = vec![
            net(Some("/mnt/Anime"), "//10.10.10.10/Anime"),
            net(Some("/mnt/Download"), "//10.10.10.10/Download"),
            net(Some("/mnt/nas1/Media"), "//10.10.10.10/Media"),
            net(Some("/mnt/nas2/Media"), "//10.10.10.20/Media"),
            net(None, "//10.10.10.10/Fallback"),
        ];
        assert_eq!(network_label(&volumes[0], &volumes), "Anime");
        assert_eq!(network_label(&volumes[1], &volumes), "Download");
        assert_eq!(network_label(&volumes[2], &volumes), "Media (//10.10.10.10/Media)");
        assert_eq!(network_label(&volumes[3], &volumes), "Media (//10.10.10.20/Media)");
        assert_eq!(network_label(&volumes[4], &volumes), "//10.10.10.10/Fallback");
    }

    #[test]
    fn this_machine_has_a_root_drive_first() {
        let d = drives();
        assert!(!d.is_empty());
        assert_eq!(d[0].0.root, PathBuf::from("/"));
        assert_eq!(d[0].0.letter, 'C');
        assert!(d[0].0.total > 0);
    }

    #[test]
    fn unmounted_drive_reports_zero_used_fraction() {
        let d = Drive {
            root: PathBuf::from("/run/media/user/Data"),
            letter: 'D',
            label: "Data".into(),
            kind: DriveKind::Fixed,
            total: 500_000_000_000,
            free: 0,
            fs: "ntfs".into(),
            external: false,
            no_media: true,
        };
        assert_eq!(d.used_fraction(), 0.0);
    }

    #[test]
    fn unmounted_volumes_with_same_label_get_distinct_device_roots() {
        let vol = |dev: &str, label: &str, mount: Option<&str>| Volume {
            dev: dev.into(),
            mount: mount.map(PathBuf::from),
            label: label.into(),
            source: format!("/dev/{dev}"),
            ..Default::default()
        };
        let mounted_a = vol("sde1", "Ventoy", Some("/run/media/user/Ventoy"));
        let unmounted_b = vol("sdf1", "Ventoy", None);
        let unmounted_efi_a = vol("sde2", "VTOYEFI", None);
        let unmounted_efi_b = vol("sdf2", "VTOYEFI", None);
        assert_eq!(mounted_a.root(), PathBuf::from("/run/media/user/Ventoy"));
        assert_eq!(unmounted_b.root(), PathBuf::from("/dev/sdf1"));
        assert_eq!(unmounted_efi_a.root(), PathBuf::from("/dev/sde2"));
        assert_eq!(unmounted_efi_b.root(), PathBuf::from("/dev/sdf2"));
        assert_ne!(mounted_a.root(), unmounted_b.root());
        assert_ne!(unmounted_efi_a.root(), unmounted_efi_b.root());
    }

    #[test]
    fn android_mtp_and_fuse_removable_mounts_are_detected_without_touching_network_or_portals() {
        let text = concat!(
            "101 25 0:62 / /media/Xiaomi\\04013T rw,nosuid,nodev - fuse.aft-mtp-mount aft-mtp-mount rw\n",
            "102 25 0:63 / /run/media/user/Pixel\\0408 rw - fuse.simple-mtpfs simple-mtpfs rw\n",
            "103 25 0:64 / /media/Galaxy\\040S24 rw - fuse3 aft-mtp-mount rw\n",
            "104 25 0:65 / /mnt/nas rw - fuse.sshfs user@nas:/data rw\n",
            "105 25 0:66 / /run/user/1000/doc rw - fuse.portal portal rw\n",
        );
        let mounts = parse_mountinfo(text);
        let vols = removable_fuse_volumes(&mounts, &[]);
        assert_eq!(vols.len(), 3);
        assert_eq!(vols[0].label, "Xiaomi 13T");
        assert_eq!(vols[0].mount.as_deref(), Some(Path::new("/media/Xiaomi 13T")));
        assert!(vols[0].removable && vols[0].usb && !vols[0].network && vols[0].dev.is_empty());
        assert_eq!(vols[0].fs, "MTP");
        assert_eq!(vols[1].label, "Pixel 8");
        assert_eq!(vols[2].label, "Galaxy S24");
    }

    #[test]
    fn gvfs_mtp_and_ptp_directory_names_become_readable_labels() {
        assert_eq!(gvfs_device_label("mtp:host=Xiaomi_13T_Pro_abc12345"), Some("Xiaomi 13T Pro".into()));
        assert_eq!(gvfs_device_label("mtp:host=Google_Pixel%208"), Some("Google Pixel 8".into()));
        assert_eq!(gvfs_device_label("gphoto2:host=Canon_EOS_R6_00112233"), Some("Canon EOS R6".into()));
        assert_eq!(gvfs_device_label("smb-share:server=nas,share=docs"), None);
    }
}
