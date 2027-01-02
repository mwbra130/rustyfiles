//! rf-archive: archive reading / extraction / creation / editing for the "Sıkıştır / Çıkar" actions
//! and for browsing archives like folders.
//!
//! Windows-only (ZIP timestamps go through the Windows time-zone APIs). Every function here is
//! blocking (disk + CPU): call off the UI thread. Rust / C dependencies: `zip`, `sevenz-rust2`,
//! `tar` + `flate2` / `zstd` / `lzma-rust2` / `bzip2` (libbz2-rs, pure Rust), our own `rarchive`
//! (RAR, and ZIP / 7z reading), `hadris-iso` / `hadris-udf` (pure Rust).
//!
//! | Format | List / extract | Create | Add / delete | Password |
//! |---|---|---|---|---|
//! | zip | yes | yes (deflate / store) | yes (raw copy of untouched entries) | read ZipCrypto + AES; write AES-256 |
//! | 7z | yes | yes (LZMA2 / copy) | yes (raw copy of untouched blocks) | read + write AES-256 (+ header encryption) |
//! | tar, tar.gz / tgz, tar.zst / tzst, tar.xz / txz, tar.bz2 / tbz2 | yes | tar.zst only | yes (same codec) | no |
//! | gz, xz, zst, bz2 (single file) | yes | no | no | no |
//! | rar 1.5 - 5 (incl. `.partN.rar`, `.r00` sets) | yes | no | no | read (RAR 3 - 5) |
//! | iso (ISO 9660 + Rock Ridge + Joliet, UDF 1.02 - 2.01) | yes | no | no | no |
//!
//! Split volumes (`name.7z.001`, `name.zip.001`, `name.tar.zst.001`, `name.001`, `name.iso.001`)
//! are read through one chained reader; give the first part (`.001`). The inner format comes from
//! the name before `.001` or from the magic bytes (zip / 7z). See [`volume_set`]. RAR sets are
//! followed by rarchive from any part's path.
//!
//! Known gaps:
//! * Creating RAR / ISO, creating tar.xz / tar.bz2 (zip, 7z, tar, tar.gz and tar.zst are written,
//!   optionally cut into `.001` parts).
//! * RAR 1.3 / 1.4, the RAR 1.5 / 2.0 encryption, a set with a part missing and RAR 7
//!   dictionaries over 4 GB are refused with a message saying why (nothing is written); RAR split
//!   as `x.rar.001` is not supported.
//! * UDF 2.50+ (metadata / virtual partitions: Blu-ray, rewritable media) and multi-session ISOs.
//! * Spanned zips in the `.z01` style (only 7-Zip style `.001` splits).
//! * Editing: tar entries other than files / dirs / links are dropped, non-UTF-8 tar names are
//!   rewritten lossily; archives are rewritten as a whole.
//!
//! # Passwords
//! [`list_with`], [`extract_with`], [`add`], [`delete`] take [`Options`]. A missing / wrong
//! password surfaces as a [`PasswordError`] inside the `anyhow::Error` (`downcast_ref`).
//! [`needs_password`] is a cheap probe. [`compress_with`] encrypts zip / 7z; tar.zst refuses.
//!
//! # Extraction policy
//! * Entry names are validated before anything is written to disk (zip / 7z) or when reached
//!   (tar streams): absolute paths and `..` components abort the whole extraction with an error
//!   (zip-slip protection). On Windows, characters it does not allow in a name (`< > : " | ? *`, control
//!   characters, a trailing dot or space) are written as `_`, as Explorer and 7-Zip do, which also
//!   leaves no drive prefix (`C:`) or alternate data stream (`file:stream`) to be written.
//! * **Existing files are never overwritten** unless [`Options::taken`] says so: a colliding file is auto-renamed to
//!   `name (2).ext`, `name (3).ext`, ... Directories merge into existing directories.
//! * Before extraction, [`extract_asking_planned`] checks the listing for names that collide under the destination's
//!   case rules (issue 5103); the UI asks once per archive and can keep both, first or last. ZIP/7z/RAR/ISO are
//!   preflighted; tar streams stay one pass. Existing `extract_with` / `extract_asking` behavior is unchanged.
//! * Off Windows, symbolic links of zip / 7z / tar and of a rar up to version 4 are made after all files, and only when they stay inside
//!   the destination (see `links`). Other links, and every link on Windows, are skipped (counted in [`ExtractStats::skipped`]).
//! * File times are restored from the entry time. Directory times are not. The created time
//!   takes the entry time too since a plain archive entry carries no true created time and
//!   Windows would otherwise stamp the extraction moment.
//! * Off Windows, the Unix permissions of zip / 7z / tar / rar are restored too, within the umask and without the set-uid, set-gid and
//!   sticky bits; a folder that was there keeps its own.
//! * On the Mac, everything written gets the download mark of the archive, when it has one (see `quarantine`).

mod names;
mod timeconv;
mod convert;
mod collision;
mod direct;
mod edit;
mod holes;
mod iso;
mod links;
pub use links::recheck_links;
mod own;
pub mod tr;

/// Read individual ZIP members when the caller needs to validate a package before
/// writing any of it. Keep the ZIP implementation shared with the archive browser.
pub use zip::ZipArchive;
/// And for writing one from files whose names in it are the caller's (the settings export with its themes).
pub use zip::{ZipWriter, write::SimpleFileOptions};
mod pardeflate;
mod parwrite;
mod quarantine;
mod zone;
mod rar;
mod volume;
mod winrar;
mod zipwrite;

pub use edit::{EditStats, Member, MemberChanged, add, add_clashes, add_with, create_dir, delete, is_editable, member, put_back, rename};
pub use names::set_name_guess;
#[cfg(not(windows))]
pub use names::{set_east_asian_names, set_page_encoder};
pub use volume::volume_set;
pub use winrar::{compress_rar, rar_exe};
pub use collision::{CaseConflict, CollisionChoice, ConflictEntry, plan as plan_case_conflicts};
use volume::{open_source, source_len};

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};

const CHUNK: usize = 256 * 1024;
const REPARSE_POINT: u32 = 0x400;

/// Returned (inside `anyhow::Error`, detect with `downcast_ref::<Cancelled>()`) when the
/// `cancelled` callback fired.
#[derive(Debug, Clone, Copy)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("İptal edildi")
    }
}
impl std::error::Error for Cancelled {}

/// Returned (inside `anyhow::Error`, detect with `downcast_ref::<PasswordError>()`) when an
/// archive is encrypted and no password / a wrong password was supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordError {
    /// The archive is encrypted and no password was given.
    Required,
    /// A password was given but it does not decrypt the archive.
    Wrong,
}

impl std::fmt::Display for PasswordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PasswordError::Required => crate::tr::tr("Bu arşiv parolalı"),
            PasswordError::Wrong => crate::tr::tr("Parola yanlış"),
        })
    }
}
impl std::error::Error for PasswordError {}

/// An operation can outlive the password cache, so its own copy must be wiped on drop too (#6264).
pub type Password = zeroize::Zeroizing<String>;

/// Options for reading ([`list_with`], [`extract_with`], [`add`], [`delete`]).
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub password: Option<Password>,
    /// Extraction only: paths inside the archive to write (a folder brings everything under
    /// it); empty = everything. Zip, 7z and RAR skip the other members without decoding them
    /// where the format allows; other formats read past them.
    pub only: Vec<String>,
    /// Match the spelling from the archive's own listing. Typed paths stay case-insensitive by default.
    pub only_case_sensitive: bool,
    /// Extraction only: the most bytes written in all. A member whose stream turns out bigger than its header said stops the
    /// extraction with an error, whatever the header claimed (a private security report: a small crafted archive selected for the
    /// preview could fill the temp folder). `None`: no limit (an extraction the user asked for, with its progress and its Cancel).
    pub max_bytes: Option<u64>,
    /// Extraction only: what becomes of files whose names the destination has already, by their path in it. A file that is not in
    /// here keeps both.
    pub taken: HashMap<PathBuf, Taken>,
}

/// What an extraction does with a file whose name the destination has already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// Both stay, the new one as `name (2).ext`.
    KeepBoth,
    /// Both stay, the new one under this name.
    As(String),
    Replace,
    Skip,
}

/// A file of an archive whose name the destination has already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clash {
    /// Its path in the archive, `/` separated.
    pub name: String,
    pub size: u64,
    /// Unix milliseconds, 0 when unknown.
    pub modified_ms: i64,
    /// The file that is there.
    pub there: PathBuf,
}

/// Where [`extract_asking`] puts what it extracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Into the folder given.
    Folder,
    /// Into a folder in it named after the archive.
    Named,
    /// Into one of the two, as [`smart_dest`] picks.
    Smart,
}

thread_local! {
    /// [`Options::max_bytes`] of the extraction running on this thread (the writers read it where the options do not reach).
    static MAX_BYTES: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    /// The downloaded mark of the archive being extracted, for this extraction's writers (see [`zone`]).
    static MARK: std::cell::RefCell<zone::Mark> = const { std::cell::RefCell::new(None) };
}

/// The error an extraction stops with when it writes more than [`Options::max_bytes`].
fn too_big() -> anyhow::Error {
    anyhow::anyhow!(crate::tr::tr("Arşiv girdisi bildirdiğinden çok daha büyük açılıyor; durduruldu"))
}

/// The most bytes [`list_with`] decodes to tell the size of a single compressed file (`.xz`, `.bz2`, `.zst`): a small crafted file
/// can decode to terabytes, and listing it read all of them (a private security report). Bigger is shown with no size.
const LIST_DECODE_MAX: u64 = 1 << 30;

/// The most members a tar listing reads.
const LIST_TAR_MAX: usize = 2_000_000;

/// The `Options::only` matcher, with the answers of `Options::taken`. The selection is a set:
/// it is asked about every member of the archive, and scanning it each time made extracting a
/// large selection from a large archive quadratic in the two sizes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Only(HashSet<String>, HashMap<PathBuf, Taken>, bool);

impl Only {
    pub(crate) fn new(opts: &Options) -> Only {
        let selected = opts.only.iter().map(|s| only_norm(s, opts.only_case_sensitive)).filter(|s| !s.is_empty()).collect();
        Only(selected, opts.taken.clone(), opts.only_case_sensitive)
    }

    /// Where the file `rel` is written when `at` is its place, and whether it replaces the one there.
    pub(crate) fn settle(&self, rel: &Path, at: PathBuf) -> (PathBuf, bool) {
        let over = self.1.get(rel) == Some(&Taken::Replace);
        (renamed_as(self.1.get(rel), at), over)
    }

    /// Whether `rel` itself is a selected item, not something in a selected folder.
    pub(crate) fn picked(&self, rel: &Path) -> bool {
        self.0.contains(&*only_norm_cow(&rel.to_string_lossy(), self.2))
    }

    /// The selected item that brings `p` (both through [`only_norm`]): `p` itself, or the
    /// longest folder above it, which is a prefix of `p` ending just before a `/`. Asking the
    /// set about those few prefixes replaces scanning the whole selection. An internal `//`
    /// stays as it is, so a selected `a//b` still brings `a//b/c` and not `a/b`.
    fn bringing<'a>(&self, p: &'a str) -> Option<&'a str> {
        if self.0.contains(p) {
            return Some(p);
        }
        // Longest first, so the first hit is the deepest selected folder above `p`.
        p.match_indices('/').rev().map(|(i, _)| &p[..i]).find(|s| self.0.contains(*s))
    }

    /// How many folders of `rel` are above the selected item that brings it (0 when everything is extracted).
    pub(crate) fn above(&self, rel: &Path) -> usize {
        let rel = rel.to_string_lossy();
        let p = only_norm_cow(&rel, self.2);
        self.bringing(&p).map_or(0, |s| s.matches('/').count())
    }

    pub(crate) fn wants(&self, rel: &Path) -> bool {
        if self.1.get(rel) == Some(&Taken::Skip) {
            return false;
        }
        if self.0.is_empty() {
            return true;
        }
        let rel = rel.to_string_lossy();
        let p = only_norm_cow(&rel, self.2);
        self.bringing(&p).is_some()
    }
}

fn only_norm(s: &str, case_sensitive: bool) -> String {
    let path = s.replace('\\', "/");
    let path = path.trim_matches('/');
    if case_sensitive { path.to_owned() } else { path.to_lowercase() }
}

/// [`only_norm`] without the allocation when it would hand back the same text: no `\` to turn
/// into `/`, no edge `/` to trim, and lowercasing cannot change it. Case-sensitive matching
/// never lowercases; otherwise plain ASCII with no capital is already lowercase, while a
/// non-ASCII letter might still fold (the Kelvin sign folds to `k`), so those take the
/// allocating path, as does anything else the check cannot prove unchanged.
fn only_norm_cow<'a>(s: &'a str, case_sensitive: bool) -> Cow<'a, str> {
    let unchanged = !s.contains('\\') && !s.starts_with('/') && !s.ends_with('/')
        && (case_sensitive || (s.is_ascii() && !s.bytes().any(|b| b.is_ascii_uppercase())));
    if unchanged { Cow::Borrowed(s) } else { Cow::Owned(only_norm(s, case_sensitive)) }
}

impl Options {
    /// The password, `None` when absent or empty.
    fn pw(&self) -> Option<&str> {
        self.password.as_deref().map(String::as_str).filter(|p| !p.is_empty())
    }
}

/// Options for creating archives ([`compress_with`]).
#[derive(Debug, Clone, Default)]
pub struct CompressOptions {
    /// Encrypts the archive: AES-256 for zip, AES-256 with header encryption for 7z.
    pub password: Option<String>,
    /// 7z only: the LZMA2 dictionary in bytes instead of the level's own (a bigger one finds
    /// repeats further apart and needs about 11 times its size in memory per thread).
    pub dict_size: Option<u64>,
    /// Writes the archive in parts of this many bytes (`name.zip.001`, `.002`, ..., as 7-Zip
    /// does); an archive that fits in one part stays one file.
    pub volume_size: Option<u64>,
}

/// One archive member as shown in the preview list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// Name inside the archive, `/` separated, as stored (not sanitized; a tar's leading `./` is dropped).
    pub path: String,
    /// Uncompressed size (0 for directories).
    pub size: u64,
    /// Compressed size when the format records it per entry (zip, 7z); 0 = unknown (tar family).
    pub packed: u64,
    pub is_dir: bool,
    /// Unix milliseconds, 0 when unknown.
    pub modified_ms: i64,
    /// The member's content is encrypted (a password is needed to read it).
    pub encrypted: bool,
    /// The member is a symbolic / hard link (a redirection record, not file content).
    pub is_link: bool,
}

/// Progress report. For zip / 7z the unit is uncompressed bytes. For tar-family streams and
/// single-file gz / xz / zst the unit is *compressed* bytes consumed from the archive file
/// (the uncompressed total is not known without a full pass).
#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub done_bytes: u64,
    pub total_bytes: u64,
    /// Entry currently being processed (archive-relative name).
    pub current: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtractStats {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// Files that were auto-renamed because the name already existed.
    pub renamed: u64,
    /// Links that were not made.
    pub skipped: u64,
}

/// What [`convert`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    /// The new archive.
    pub path: PathBuf,
    /// Links of the old one that are not in it: what they lead to is not in the archive, or it does not say.
    pub links_left_out: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    SevenZ,
    TarZst,
    /// Plain tar: nothing is compressed.
    Tar,
    TarGz,
}

impl Format {
    /// Conventional file extension (without dot).
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::SevenZ => "7z",
            Format::TarZst => "tar.zst",
            Format::Tar => "tar",
            Format::TarGz => "tar.gz",
        }
    }

    /// Whether [`CompressOptions::password`] can be used with it.
    pub fn encrypts(self) -> bool {
        matches!(self, Format::Zip | Format::SevenZ)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressStats {
    /// Final archive path (may differ from the requested one if that name was taken).
    pub path: PathBuf,
    pub files: u64,
    pub dirs: u64,
    /// Total uncompressed bytes added.
    pub bytes: u64,
    pub archive_bytes: u64,
}

// ---------------------------------------------------------------- format detection

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarZst,
    TarXz,
    TarBz2,
    Gz,
    Xz,
    Zst,
    Bz2,
    Rar,
    Iso,
}

/// (suffix, kind) — longest suffixes first.
const SUFFIXES: &[(&str, Kind)] = &[
    (".tar.gz", Kind::TarGz),
    (".tar.zst", Kind::TarZst),
    (".tar.xz", Kind::TarXz),
    (".tar.bz2", Kind::TarBz2),
    (".tbz2", Kind::TarBz2),
    (".tbz", Kind::TarBz2),
    (".tgz", Kind::TarGz),
    (".tzst", Kind::TarZst),
    (".txz", Kind::TarXz),
    (".zip", Kind::Zip),
    // zip files by another name, which the file list opens like folders: "Unsupported archive type" for a .jar (Discord, 2026-12-14)
    (".jar", Kind::Zip),
    (".apk", Kind::Zip),
    (".nupkg", Kind::Zip),
    (".vsix", Kind::Zip),
    (".rar", Kind::Rar),
    (".iso", Kind::Iso),
    (".7z", Kind::SevenZ),
    (".tar", Kind::Tar),
    (".gz", Kind::Gz),
    (".xz", Kind::Xz),
    (".zst", Kind::Zst),
    (".bz2", Kind::Bz2),
    // comic book archives
    (".cbz", Kind::Zip),
    (".cbr", Kind::Rar),
    (".cb7", Kind::SevenZ),
    (".cbt", Kind::Tar),
];

/// Extensions (without dot) that [`list`] / [`extract`] can read.
pub fn formats() -> &'static [&'static str] {
    &["zip", "jar", "apk", "nupkg", "vsix", "7z", "rar", "iso", "tar", "tar.gz", "tgz", "tar.zst", "tzst", "tar.xz", "txz", "tar.bz2", "tbz2", "tbz", "gz", "xz", "zst", "bz2", "001", "cbz", "cbr", "cb7", "cbt"]
}

/// Whether `path` has an extension we can read.
pub fn is_supported(path: &Path) -> bool {
    named_kind(path).is_some()
}

/// Whether `name` looks like a supported archive by filename alone, without opening the file.
/// Bare `name.001` files need magic-byte sniffing and return `false` here (matching `is_browsable_by_name`).
pub fn is_supported_name(name: &str) -> bool {
    let n = name.to_lowercase();
    if let Some((base, num)) = volume::split_number(&n) {
        return num == 1 && kind_of_name(base).is_some();
    }
    kind_of_name(&n).is_some()
}

fn file_name_lower(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

// A browser can add a copy number before the final extension (issue 1973).
fn numbered_tar_kind(name: &str) -> Option<Kind> {
    let (stem, ext) = name.rsplit_once('.')?;
    let (tar, number) = stem.strip_suffix(')')?.rsplit_once(" (")?;
    if tar.strip_suffix(".tar")?.is_empty() || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match ext {
        "gz" => Some(Kind::TarGz),
        "zst" => Some(Kind::TarZst),
        "xz" => Some(Kind::TarXz),
        "bz2" => Some(Kind::TarBz2),
        _ => None,
    }
}

/// Whether a lowercase filename is a compressed tar archive with a download copy number.
pub fn is_numbered_tar_name(name: &str) -> bool {
    numbered_tar_kind(name).is_some()
}

fn kind_of_name(n: &str) -> Option<Kind> {
    if let Some(kind) = numbered_tar_kind(n) {
        return Some(kind);
    }
    if let Some(k) = SUFFIXES.iter().find(|(s, _)| n.len() > s.len() && n.ends_with(s)).map(|(_, k)| *k) {
        return Some(k);
    }
    // Old-style RAR continuation volumes: x.r00, x.r01, ...
    let ext = n.rsplit_once('.').map(|(_, e)| e)?;
    let d = ext.strip_prefix('r')?;
    (d.len() >= 2 && d.bytes().all(|b| b.is_ascii_digit())).then_some(Kind::Rar)
}

/// Format of `path`: [`named_kind`], and for a tar what its first bytes say about the compression.
///
/// WHY (issue #8543): `tar -czf backup.tar folder` makes a compressed tar that is only called `.tar`, and a web server or a browser can
/// unpack a `.tar.gz` on the way and keep its name. tar opens both; by the name alone neither could be read.
fn kind_of(path: &Path) -> Option<Kind> {
    let kind = named_kind(path)?;
    Some(if is_tar(kind) { sniff_tar(path).unwrap_or(kind) } else { kind })
}

/// By (lowercase) name suffix; for a split set (`x.7z.001`, `x.001`) by the name
/// before `.001`, falling back to the magic bytes of the first part. Only the first part counts.
fn named_kind(path: &Path) -> Option<Kind> {
    let n = file_name_lower(path);
    if let Some((base, num)) = volume::split_number(&n) {
        if num != 1 {
            return None;
        }
        return kind_of_name(base).or_else(|| sniff_kind(path));
    }
    // Comic book archives are often misnamed (a zip called .cbr): trust the content.
    if [".cbz", ".cbr", ".cb7"].iter().any(|s| n.ends_with(s)) {
        if let Some(k) = sniff_kind(path) {
            return Some(k);
        }
    }
    kind_of_name(&n)
}

/// Detects zip / 7z / rar by magic bytes.
fn sniff_kind(path: &Path) -> Option<Kind> {
    let mut f = File::open(path).ok()?;
    let mut b = [0u8; 6];
    f.read_exact(&mut b).ok()?;
    if &b == b"7z\xBC\xAF\x27\x1C" {
        Some(Kind::SevenZ)
    } else if b[0] == b'P' && b[1] == b'K' && matches!((b[2], b[3]), (3, 4) | (5, 6)) {
        Some(Kind::Zip)
    } else if &b == b"Rar!\x1a\x07" {
        Some(Kind::Rar)
    } else {
        None
    }
}

/// How a tar is compressed, by its magic bytes; `None` when they say nothing (a tar from before the "ustar" mark has none).
fn sniff_tar(path: &Path) -> Option<Kind> {
    let mut b = Vec::new();
    File::open(path).ok()?.take(262).read_to_end(&mut b).ok()?;
    match b[..] {
        _ if b.ends_with(b"ustar") => Some(Kind::Tar),
        [0x1f, 0x8b, ..] => Some(Kind::TarGz),
        [0x28, 0xb5, 0x2f, 0xfd, ..] => Some(Kind::TarZst),
        [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Some(Kind::TarXz),
        // (with the start of its first block: an old tar can begin with a file called "BZh1.txt")
        [b'B', b'Z', b'h', b'1'..=b'9', 0x31, 0x41, 0x59, ..] => Some(Kind::TarBz2),
        _ => None,
    }
}

/// Splits `a.tar.gz` -> (`a`, `.tar.gz`); falls back to the last extension.
fn split_name(name: &str) -> (&str, &str) {
    if let Some((base, _)) = volume::split_number(name) {
        let (stem, _) = split_name(base);
        return (stem, &name[stem.len()..]);
    }
    // x.part1.rar -> stem "x"
    let lower_name = name.to_ascii_lowercase();
    if let Some(stem) = lower_name.strip_suffix(".rar") {
        if let Some(i) = stem.rfind(".part") {
            let digits = &stem[i + 5..];
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return (&name[..i], &name[i..]);
            }
        }
    }
    let lower = name.to_lowercase();
    // (a browser's second copy, `x.tar (1).gz`: the folder it is extracted to is "x", not "x.tar (1)")
    if is_numbered_tar_name(&lower)
        && let Some(i) = name.rfind(" (")
        && let (Some(a), Some(b)) = (name.get(..i.saturating_sub(4)), name.get(i.saturating_sub(4)..))
    {
        return (a, b);
    }
    for (s, _) in SUFFIXES {
        if lower.len() > s.len() && lower.ends_with(s) {
            // lowercasing can change byte lengths (İ): only cut on a real char boundary
            let cut = name.len().saturating_sub(s.len());
            if let (Some(a), Some(b)) = (name.get(..cut), name.get(cut..)) {
                return (a, b);
            }
        }
    }
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// First free `dir\name`, `dir\name (2)`, ... If `keep_ext`, the number goes before the
/// extension (`name (2).ext`, known archive suffixes such as `.tar.gz` count as one extension).
fn unique_path(p: &Path, keep_ext: bool) -> PathBuf {
    if fs::symlink_metadata(p).is_err() {
        return p.to_path_buf();
    }
    numbered_path(p, keep_ext)
}

/// First free numbered name `dir\name (2)`, `dir\name (3)`, ... even if the bare `p` is still free.
/// Used when a file must yield the bare name to a folder that extraction has not made yet.
fn numbered_path(p: &Path, keep_ext: bool) -> PathBuf {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = if keep_ext { split_name(&name) } else { (name.as_str(), "") };
    let dir = p.parent().unwrap_or(Path::new(""));
    for n in 2..100_000u32 {
        let cand = dir.join(format!("{stem} ({n}){ext}"));
        if fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
    }
    p.to_path_buf()
}

/// `rel` with every folder of it that a link already holds in `dest` made under a free name instead (`sub (2)`), the same name for
/// every member below it (`relinked` remembers them for one extraction). `last` says whether `rel`'s own last part is a folder to look at too (a folder member);
/// a file's last part is left to `create_new`, which never opens through a link.
///
/// WHY (a private security report): the member names are checked (no `..`, nothing absolute, no link
/// members), but the folders between `dest` and a member were not. An archive member `sub/x.txt` extracted into a folder that
/// holds a link `sub -> <somewhere else>` was written there: `create_dir_all` and `open` follow a link at any of them. "Extract
/// here" reached it, since an archive with one top folder is extracted straight into the current folder. Only a real link counts
/// (a symbolic link; on Windows a junction too): a OneDrive folder is a reparse point as well and must still be merged into.
/// `dest` itself is not looked at: the user chose it, and it may well be reached through a link.
pub(crate) fn unlinked(dest: &Path, rel: &Path, last: bool, relinked: &mut std::collections::HashMap<PathBuf, PathBuf>) -> Result<PathBuf> {
    let parts: Vec<_> = rel.components().collect();
    let checked = if last { parts.len() } else { parts.len().saturating_sub(1) };
    let mut out = PathBuf::new();
    for (i, part) in parts.iter().enumerate() {
        out.push(part);
        if i >= checked {
            continue;
        }
        if let Some(moved) = relinked.get(&out) {
            out = moved.clone();
            continue;
        }
        let full = dest.join(&out);
        if fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            let free = unique_path(&full, false);
            let moved = free.strip_prefix(dest).map(Path::to_path_buf).unwrap_or_default();
            if free == full || moved.as_os_str().is_empty() {
                bail!(crate::tr::tr("Güvensiz arşiv girdisi (bağlantı): {name}").replace("{name}", &rel.display().to_string()));
            }
            relinked.insert(out.clone(), moved.clone());
            out = moved;
        }
    }
    Ok(out)
}

/// Files' "Extract to <name>\" target: a folder next to the archive, named after it without the
/// archive extension (`photos.tar.gz` -> `photos`), made unique (`photos (2)`) if it exists.
pub fn smart_extract_dir(archive: &Path) -> PathBuf {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, _) = split_name(&name);
    let stem = if stem.is_empty() { "Arşiv" } else { stem };
    let dir = archive.parent().unwrap_or(Path::new("")).join(stem);
    unique_path(&dir, false)
}

/// The one top-level name everything in the archive is under (`photos/a.jpg`, `photos/b/c.jpg`
/// -> `photos`), when it is a folder. None for loose members, several top-level names, a
/// single file, or an empty archive.
pub fn single_root(entries: &[ArchiveEntry]) -> Option<String> {
    let mut root: Option<&str> = None;
    let mut is_dir = false;
    for e in entries {
        let p = e.path.trim_matches(|c| c == '/' || c == '\\');
        if p.is_empty() {
            continue;
        }
        let (top, rest) = match p.find(['/', '\\']) {
            Some(i) => (&p[..i], true),
            None => (p, false),
        };
        match root {
            None => root = Some(top),
            Some(r) if r.eq_ignore_ascii_case(top) => {}
            Some(_) => return None,
        }
        is_dir |= rest || e.is_dir;
    }
    root.filter(|_| is_dir).map(str::to_string)
}

/// Where a "smart" extraction into `into` writes, and the folder that then holds the result.
/// An archive whose members are all under one folder is extracted as is (no second wrapper
/// folder around it); one with a single file too; anything else goes into a new folder named
/// after the archive.
pub fn smart_dest(archive: &Path, into: &Path, entries: &[ArchiveEntry]) -> (PathBuf, PathBuf) {
    if let Some(root) = single_root(entries) {
        return (into.to_path_buf(), into.join(if cfg!(windows) { windows_safe(&root).into_owned() } else { root }));
    }
    let files = entries.iter().filter(|e| !e.is_dir).count();
    if files == 1 && entries.iter().all(|e| !e.path.trim_matches('/').contains(['/', '\\'])) {
        return (into.to_path_buf(), into.to_path_buf());
    }
    let d = named_dir(archive, into);
    (d.clone(), d)
}

/// A new folder in `into` named after the archive (`photos.tar.gz` -> `photos`, `photos (2)`).
pub fn named_dir(archive: &Path, into: &Path) -> PathBuf {
    unique_path(&own_dir(archive, into), false)
}

/// [`named_dir`] without the number, whether it is there or not.
fn own_dir(archive: &Path, into: &Path) -> PathBuf {
    into.join(own_dir_name(archive))
}

/// The name of the folder an archive gets when it is extracted to its own folder (`comic.cbz` -> `comic`, `x.part1.rar` -> `x`).
/// The menus show this name too, so that they name the folder that is made.
pub fn own_dir_name(archive: &Path) -> String {
    let name = archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    own_name(split_name(&name).0).unwrap_or_else(|| "Arşiv".into())
}

/// An archive's name without its ending as the name of what comes out of it; none when nothing but dots and spaces is left. Such a
/// name is no name to Windows, which strips them: the result would land in the folder itself or the one above it.
fn own_name(stem: &str) -> Option<String> {
    if stem == "." || stem == ".." {
        return None;
    }
    if !cfg!(windows) {
        return (!stem.is_empty()).then(|| stem.to_string());
    }
    let kept = stem.trim_end_matches(['.', ' ']);
    (!kept.is_empty()).then(|| windows_safe(kept).into_owned())
}

// ---------------------------------------------------------------- name sanitizing

/// A device name of Windows (CON, NUL, COM1… with or without an extension) can't be a file:
/// written as is it vanishes (NUL) or fails. Such a member is kept as `NUL_.txt`.
fn windows_safe(comp: &str) -> Cow<'_, str> {
    let stem = comp.split('.').next().unwrap_or("").trim_end_matches(' ');
    let port = matches!(stem.len(), 4 | 5) && stem.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("COM") || p.eq_ignore_ascii_case("LPT"));
    let reserved = match stem.len() {
        3 => ["CON", "PRN", "AUX", "NUL"].iter().any(|r| stem.eq_ignore_ascii_case(r)),
        4 => port && stem.as_bytes()[3].is_ascii_digit(),
        5 => port && matches!(stem.get(3..), Some("¹" | "²" | "³")),
        6 => stem.eq_ignore_ascii_case("CONIN$"),
        7 => stem.eq_ignore_ascii_case("CONOUT$"),
        _ => false,
    };
    if !reserved {
        return comp.into();
    }
    match comp.find('.') {
        Some(i) => format!("{}_{}", &comp[..i], &comp[i..]).into(),
        None => format!("{comp}_").into(),
    }
}

/// A name part with the characters Windows does not allow replaced by `_` (`< > : " | ? *`, control characters, and a dot or space
/// at the end, which Win32 would strip): Explorer and 7-Zip extract such members this way, where we stopped the whole extraction
/// on them (Discord #general, 2026-12-16). The separators are not here: a `/` or `\\` has split the name into parts already.
fn legal_chars(comp: &str) -> Cow<'_, str> {
    if !comp.ends_with(['.', ' ']) && !comp.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control()) {
        return comp.into();
    }
    let mut out: String = comp.chars().map(|c| if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() { '_' } else { c }).collect();
    let kept = out.trim_end_matches(['.', ' ']).len();
    if kept < out.len() {
        let tail = out.len() - kept;
        out.truncate(kept);
        out.push_str(&"_".repeat(tail));
    }
    out.into()
}

/// Whether Windows takes a file of this name for another item: it drops a dot or a space at the end, and a device's name is the device.
fn misread(name: &str) -> bool {
    cfg!(windows) && (name.ends_with(['.', ' ']) || &*windows_safe(name) != name)
}

/// Whether a name anywhere in `p` is one Windows misreads, whatever form the path has.
fn has_misread(p: &Path) -> bool {
    p.components().any(|c| matches!(c, std::path::Component::Normal(n) if misread(&n.to_string_lossy())))
}

/// `p` as a file call has to get it to reach the item of exactly that name: with a name Windows misreads in it the `\\?\` form, any
/// other path as it is. (`rf_win::wide::exact` does the same; this crate cannot use it.)
///
/// WHY: `Studio Inc.` was looked for as `Studio Inc`. The folder beside it was packed under its name, and with none beside it, it was
/// taken for one deleted since the listing and left out without a word.
fn exact(p: &Path) -> Cow<'_, Path> {
    use std::path::{Component, Prefix};
    if !p.is_absolute() || !has_misread(p) {
        return p.into();
    }
    let mut out = std::ffi::OsString::from(r"\\?\");
    for c in p.components() {
        match c {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(d) => out.push(format!("{}:", char::from(d))),
                Prefix::UNC(server, share) => {
                    out.push(r"UNC\");
                    out.push(server);
                    out.push(r"\");
                    out.push(share);
                }
                _ => return p.into(),
            },
            Component::Normal(name) => {
                out.push(r"\");
                out.push(name);
            }
            // (that form does not know `..`)
            Component::ParentDir => return p.into(),
            Component::RootDir | Component::CurDir => {}
        }
    }
    PathBuf::from(out).into()
}

/// Where the member listed as `name` is written below the folder it is extracted into: on Windows a character a file cannot have
/// becomes `_`, and a device's name gets one at its end. [`Options::only`] is matched against this path. `None` for the archive's
/// root and for a name that is refused.
pub fn written_as(name: &str) -> Option<PathBuf> {
    sanitize(name).ok().flatten()
}

/// Validates an archive member name and turns it into a relative path. `Ok(None)` for names
/// that denote the archive root (`./`, empty). Errors on anything that could escape the target.
fn sanitize(name: &str) -> Result<Option<PathBuf>> {
    // A normal name is used as it is. Copying it and every part of it was most of what checking
    // the names of a big archive cost, and one entry is checked several times.
    let n: Cow<'_, str> = if name.contains('\\') { name.replace('\\', "/").into() } else { name.into() };
    if n.starts_with('/') {
        bail!(crate::tr::tr("Güvensiz arşiv girdisi (mutlak yol): {name}").replace("{name}", &name));
    }
    let mut out = PathBuf::new();
    for comp in n.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." || comp.contains('\0') {
            bail!(crate::tr::tr("Güvensiz arşiv girdisi (yol geçişi): {name}").replace("{name}", &name));
        }
        // Win32 strips trailing dots/spaces, so ".. " would resolve to "..".
        if cfg!(windows) && comp.trim_end_matches(['.', ' ']).is_empty() {
            bail!(crate::tr::tr("Güvensiz arşiv girdisi (geçersiz ad): {name}").replace("{name}", &name));
        }
        // Elsewhere the name stays: callers look for a member under the name it is listed with.
        if cfg!(windows) {
            let legal = legal_chars(comp);
            out.push(&*windows_safe(&legal));
        } else {
            out.push(comp);
        }
    }
    Ok(if out.as_os_str().is_empty() { None } else { Some(out) })
}

// ---------------------------------------------------------------- readers

struct Counting<R> {
    inner: R,
    n: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.n.set(self.n.get() + k as u64);
        Ok(k)
    }
}

/// The content of a gz or bz2 file: one compressed stream, or several one after another. Zeros after the last one are filling, as a
/// tape or a disk image leaves it, and gzip and bzip2 pass over them: the decoders took them for a broken stream, and nothing was extracted.
struct Members<R, D> {
    /// The stream being read; none once the last one is over.
    now: Option<D>,
    open: fn(R) -> D,
    back: fn(D) -> R,
}

impl<R: BufRead, D: Read> Members<R, D> {
    fn new(from: R, open: fn(R) -> D, back: fn(D) -> R) -> Self {
        Members { now: Some(open(from)), open, back }
    }
}

impl<R: BufRead, D: Read> Read for Members<R, D> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while let Some(stream) = &mut self.now {
            let n = stream.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            let Some(mut rest) = self.now.take().map(self.back) else { break };
            loop {
                let bytes = rest.fill_buf()?;
                if bytes.is_empty() {
                    return Ok(0);
                }
                let zeros = bytes.iter().take_while(|b| **b == 0).count();
                let filling = zeros == bytes.len();
                rest.consume(zeros);
                if !filling {
                    break;
                }
            }
            self.now = Some((self.open)(rest));
        }
        Ok(0)
    }
}

/// Opens the (decompressed) byte stream of a tar / single-file archive.
fn open_stream(kind: Kind, path: &Path, counter: Rc<Cell<u64>>) -> Result<Box<dyn Read>> {
    let f = open_source(path).with_context(|| crate::tr::tr("Arşiv açılamadı: {path}").replace("{path}", &path.display().to_string()))?;
    let raw = BufReader::with_capacity(CHUNK, Counting { inner: f, n: counter });
    Ok(match kind {
        Kind::Tar => Box::new(raw),
        Kind::TarGz | Kind::Gz => Box::new(BufReader::with_capacity(CHUNK, Members::new(raw, flate2::bufread::GzDecoder::new, flate2::bufread::GzDecoder::into_inner))),
        Kind::TarZst | Kind::Zst => Box::new(BufReader::with_capacity(CHUNK, zstd::Decoder::with_buffer(raw)?)),
        Kind::TarXz | Kind::Xz => Box::new(BufReader::with_capacity(CHUNK, lzma_rust2::XzReader::new(raw, true))),
        Kind::TarBz2 | Kind::Bz2 => Box::new(BufReader::with_capacity(CHUNK, Members::new(raw, bzip2::bufread::BzDecoder::new, bzip2::bufread::BzDecoder::into_inner))),
        Kind::Zip | Kind::SevenZ | Kind::Rar | Kind::Iso => unreachable!("not a stream format"),
    })
}

fn is_tar(kind: Kind) -> bool {
    matches!(kind, Kind::Tar | Kind::TarGz | Kind::TarZst | Kind::TarXz | Kind::TarBz2)
}

fn mtime_ms(t: SystemTime) -> i64 {
    timeconv::unix_ms(t)
}

fn zip_mtime(dt: Option<zip::DateTime>) -> Option<SystemTime> {
    let d = dt?;
    timeconv::dos_local_to_systemtime(d.year(), d.month(), d.day(), d.hour(), d.minute(), d.second())
}

fn nt_mtime(e: &sevenz_rust2::ArchiveEntry) -> Option<SystemTime> {
    if !e.has_last_modified_date {
        return None;
    }
    let ticks: u64 = e.last_modified_date.into();
    // (from 2^63 on it is no date for Windows, and `SystemTime::from` panics)
    (1..=i64::MAX as u64).contains(&ticks).then(|| SystemTime::from(e.last_modified_date))
}

fn tar_mtime(secs: u64) -> Option<SystemTime> {
    // the tar reader gives a date before 1970 as the same 64 bits without their sign
    (secs != 0).then(|| timeconv::from_unix_secs(secs as i64)).flatten()
}

fn sz_password(opts: &Options) -> sevenz_rust2::Password {
    match opts.pw() {
        Some(p) => sevenz_rust2::Password::new(p),
        None => sevenz_rust2::Password::empty(),
    }
}

/// Reads the 7z header. Header-encrypted archives need the password already here.
fn open_7z_archive(path: &Path, opts: &Options) -> Result<sevenz_rust2::Archive> {
    let mut src = BufReader::new(open_source(path).with_context(|| crate::tr::tr("Arşiv açılamadı: {path}").replace("{path}", &path.display().to_string()))?);
    sevenz_rust2::Archive::read(&mut src, &sz_password(opts)).map_err(|e| map_7z_pw(e, opts))
}

/// Whether any block of the archive uses AES (content encrypted).
fn sz_is_encrypted(ar: &sevenz_rust2::Archive) -> bool {
    ar.blocks.iter().any(|b| b.coders.iter().any(|c| c.encoder_method_id() == sevenz_rust2::EncoderMethod::ID_AES256_SHA256))
}

/// Maps a 7z error; password-related failures become [`PasswordError`].
fn map_7z_pw(e: sevenz_rust2::Error, opts: &Options) -> anyhow::Error {
    use sevenz_rust2::Error as E;
    match e {
        E::PasswordRequired => PasswordError::Required.into(),
        E::MaybeBadPassword(_) => if opts.pw().is_some() { PasswordError::Wrong } else { PasswordError::Required }.into(),
        // A wrong password on header-encrypted archives shows up as garbage in the header.
        E::NextHeaderCrcMismatch | E::ChecksumVerificationFailed if opts.pw().is_some() => PasswordError::Wrong.into(),
        e => map_7z(e),
    }
}

// ---------------------------------------------------------------- list

/// Lists the archive contents for a preview. zip / 7z read only the central directory; tar
/// streams must be decompressed end to end (can be slow for huge archives).
pub fn list(path: &Path) -> Result<Vec<ArchiveEntry>> {
    list_with(path, &Options::default())
}

/// [`list`] with options (password). Zip names are never encrypted, so a zip lists without a
/// password; a 7z with encrypted headers fails with [`PasswordError`] when none / a wrong one is given.
pub fn list_with(path: &Path, opts: &Options) -> Result<Vec<ArchiveEntry>> {
    list_until(path, opts, &|| false)
}

/// [`list_with`] that ends with an error once `stop` says so. A compressed tar is unpacked to its end for its list, minutes for a
/// big one: whoever shows the list has to be able to give it up when nobody looks at it any more (issue 8945).
pub fn list_until(path: &Path, opts: &Options, stop: &dyn Fn() -> bool) -> Result<Vec<ArchiveEntry>> {
    list_stored(path, opts, stop).map(|stored| without_dot_root(stored.into_iter().map(|(_, e)| e).collect()))
}

/// Drops the leading "./" of member names, and the bare "./" root entry. Windows' `tar -a -cf x.zip .` writes a zip whose every
/// name begins with "./", as tar does: the tar listing dropped it, the zip and 7z listings did not, so such a zip opened as a
/// lone folder named "." (extraction and editing already skip "." in a name).
fn without_dot_root(entries: Vec<ArchiveEntry>) -> Vec<ArchiveEntry> {
    entries
        .into_iter()
        .filter_map(|mut e| {
            let mut name = e.path.as_str();
            while let Some(rest) = name.strip_prefix("./").or_else(|| name.strip_prefix(".\\")) {
                name = rest;
            }
            if name.is_empty() || name == "." {
                return None;
            }
            if name.len() != e.path.len() {
                e.path = name.to_string();
            }
            Some(e)
        })
        .collect()
}

/// [`list_with`] with the names as the archive stores them.
///
/// Each member comes with its position in the archive's full listing. Extraction uses the same
/// position to pick the archive-first / archive-last entry among identical duplicate names
/// (issue 5103), independent of parallel decoder scheduling.
fn list_stored(path: &Path, opts: &Options, stop: &dyn Fn() -> bool) -> Result<Vec<(usize, ArchiveEntry)>> {
    let kind = kind_of(path).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &path.display().to_string()))?;
    // opened once: each open reads the archive's whole directory
    let opened = match kind {
        Kind::Zip => rarchive::Archive::open(path).ok(),
        Kind::SevenZ => own_archive(path, opts)?,
        _ => None,
    };
    match kind {
        Kind::Zip if opened.is_some() => {
            // our own reader lists anything with a readable directory (split sets too)
            Ok(own_entries(&opened.unwrap()).into_iter().enumerate().collect())
        }
        Kind::Zip => {
            let mut za = zip::ZipArchive::new(BufReader::new(open_source(path)?)).context(crate::tr::tr("Zip dosyası okunamadı"))?;
            let names = names::Names::of_zip(&mut za);
            let mut out = Vec::with_capacity(za.len());
            for i in 0..za.len() {
                let f = za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?;
                out.push((
                    i,
                    ArchiveEntry {
                        path: f.name().map(|n| names.name(f.name_raw(), n).into_owned()).unwrap_or_default(),
                        size: f.size(),
                        packed: f.compressed_size(),
                        is_dir: f.is_dir(),
                        modified_ms: zip_mtime(f.last_modified()).map_or(0, mtime_ms),
                        encrypted: f.encrypted(),
                        is_link: f.is_symlink(),
                    },
                ));
            }
            Ok(out)
        }
        Kind::SevenZ if opened.is_some() => Ok(own_entries(&opened.unwrap()).into_iter().enumerate().collect()),
        Kind::SevenZ => {
            let ar = open_7z_archive(path, opts)?;
            Ok(ar
                .files
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.is_anti_item)
                .map(|(i, e)| {
                    let attributes = if e.has_windows_attributes { e.windows_attributes } else { 0 };
                    (
                        i,
                        ArchiveEntry {
                            path: e.name.clone(),
                            size: if e.is_directory { 0 } else { e.size },
                            packed: e.compressed_size,
                            is_dir: e.is_directory,
                            modified_ms: nt_mtime(e).map_or(0, mtime_ms),
                            encrypted: false,
                            is_link: attributes & REPARSE_POINT != 0 || links::is_link(attributes.into()),
                        },
                    )
                })
                .collect())
        }
        Kind::Rar => Ok(rar::list(path, opts)?.into_iter().enumerate().collect()),
        Kind::Iso => Ok(iso::list(path, opts)?.into_iter().enumerate().collect()),
        // (its members are passed over, not read: a tar of 18 GB is listed from its headers, issue 8945)
        Kind::Tar => {
            let mut ar = tar::Archive::new(Skipping::open(path, stop)?);
            list_tar(ar.entries_with_seek().context(crate::tr::tr("Tar okunamadı"))?)
        }
        k if is_tar(k) => {
            let mut ar = tar::Archive::new(Until { r: open_stream(k, path, Rc::default())?, stop });
            list_tar(ar.entries().context(crate::tr::tr("Tar okunamadı"))?)
        }
        k => {
            // Single compressed file.
            let meta = fs::metadata(path)?;
            let packed = source_len(path)?;
            let size = match k {
                Kind::Gz => gzip_isize(path).unwrap_or(0),
                _ => {
                    let s = Until { r: open_stream(k, path, Rc::default())?, stop };
                    let n = io::copy(&mut s.take(LIST_DECODE_MAX + 1), &mut io::sink()).context(crate::tr::tr("Sıkıştırılmış dosya okunamadı"))?;
                    if n > LIST_DECODE_MAX { 0 } else { n }
                }
            };
            Ok(vec![(
                0,
                ArchiveEntry {
                    path: single_name(path),
                    size,
                    packed,
                    is_dir: false,
                    modified_ms: meta.modified().map_or(0, mtime_ms),
                    encrypted: false,
                    is_link: false,
                },
            )])
        }
    }
}

/// The members a tar holds, for [`list_stored`].
fn list_tar<R: Read>(entries: tar::Entries<'_, R>) -> Result<Vec<(usize, ArchiveEntry)>> {
    let mut out = Vec::new();
    let mut names = names::TarNames::default();
    // Second names of files (hard links): the place in the list, and the file's name.
    let mut same: Vec<(usize, Vec<u8>)> = Vec::new();
    for e in entries {
        let e = e.and_then(holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
        // (of every entry, also one that is not listed)
        let name = names.name(&e.path_bytes());
        anyhow::ensure!(out.len() < LIST_TAR_MAX, crate::tr::tr("Tar arşivinde çok fazla girdi var"));
        let h = e.header();
        let t = h.entry_type();
        // (symbolic links as a ZIP lists them: the extraction makes them, so the list says they are there)
        let link = if t.is_symlink() { e.link_name_bytes().map(|to| to.len() as u64) } else { None };
        if !(t.is_file() || t.is_dir() || t.is_contiguous() || t.is_gnu_sparse() || t.is_hard_link() || link.is_some()) {
            continue;
        }
        // `tar -cf a.tar ./a.log` stores "./a.log" (and a bare "./" root entry): without the "./" the view
        // would show a folder named "." instead of the file
        let name = name.trim_start_matches("./");
        if name.is_empty() || name == "." {
            continue;
        }
        let i = out.len();
        if t.is_hard_link() {
            let to = e.link_name_bytes().unwrap_or_default();
            // (what `tar -c a a` writes for the second one)
            if tar_name(&names.known(&to)) == tar_name(name) {
                continue;
            }
            same.push((i, to.into_owned()));
        }
        out.push((
            i,
            ArchiveEntry {
                path: name.to_string(),
                size: if t.is_dir() || t.is_hard_link() { 0 } else { link.unwrap_or_else(|| e.size()) },
                packed: 0,
                is_dir: t.is_dir(),
                modified_ms: h.mtime().ok().and_then(tar_mtime).map_or(0, mtime_ms),
                encrypted: false,
                is_link: link.is_some(),
            },
        ));
    }
    size_second_names(&mut out, same, &names);
    Ok(out)
}

/// A reader that fails once `stop` says so.
struct Until<'a> {
    r: Box<dyn Read>,
    stop: &'a dyn Fn() -> bool,
}

impl Read for Until<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other("iptal"));
        }
        self.r.read(buf)
    }
}

/// An uncompressed tar whose members are jumped over. A jump past the end is the error it is when the member is read: the archive
/// is cut off, or still being written.
struct Skipping<'a> {
    // (small: after a jump the whole buffer is read again, for a header of 512 bytes)
    r: BufReader<Box<dyn volume::ReadSeek>>,
    at: u64,
    len: u64,
    stop: &'a dyn Fn() -> bool,
}

impl<'a> Skipping<'a> {
    fn open(path: &Path, stop: &'a dyn Fn() -> bool) -> Result<Self> {
        let f = open_source(path).with_context(|| crate::tr::tr("Arşiv açılamadı: {path}").replace("{path}", &path.display().to_string()))?;
        Ok(Skipping { r: BufReader::with_capacity(32 * 1024, f), at: 0, len: source_len(path)?, stop })
    }
}

impl Read for Skipping<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other("iptal"));
        }
        let n = self.r.read(buf)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Skipping<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.at.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        let to = to.filter(|to| *to <= self.len.max(self.at)).ok_or(io::ErrorKind::UnexpectedEof)?;
        // (relative: what is in the buffer already stays)
        self.r.seek_relative(to as i64 - self.at as i64)?;
        self.at = to;
        Ok(to)
    }
}

/// Cheap probe: does reading this archive's content need a password? Zip: any encrypted entry
/// (central directory only); 7z: encrypted header or an AES coder. Other formats: `false`.
pub fn needs_password(path: &Path) -> Result<bool> {
    let kind = kind_of(path).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &path.display().to_string()))?;
    let opened = if kind == Kind::Zip { own_zip(path, &Options::default()) } else { None };
    match kind {
        Kind::Zip if opened.is_some() => Ok(opened.unwrap().needs_password()),
        Kind::Zip => {
            let mut za = zip::ZipArchive::new(BufReader::new(open_source(path)?)).context(crate::tr::tr("Zip dosyası okunamadı"))?;
            for i in 0..za.len() {
                if za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?.encrypted() {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Kind::SevenZ => match rarchive::Archive::open(path) {
            Err(rarchive::Error::NeedPassword) => Ok(true),
            Ok(a) if a.can_extract() => Ok(a.needs_password()),
            _ => match open_7z_archive(path, &Options::default()) {
                Ok(ar) => Ok(sz_is_encrypted(&ar)),
                Err(e) if e.downcast_ref::<PasswordError>().is_some() => Ok(true),
                Err(e) => Err(e),
            },
        },
        Kind::Rar => rar::needs_password(path),
        _ => Ok(false),
    }
}

/// Checks a password before anything is extracted: `Err(PasswordError::Wrong)` when it does
/// not open the archive. ZIP names are never encrypted, so a listing alone can't tell; this
/// decrypts the start of the first protected entry instead (AES has a verifier, ZipCrypto a
/// check byte — the rare false positive surfaces later as a CRC error mapped to `Wrong`).
pub fn check_password(path: &Path, opts: &Options) -> Result<()> {
    let kind = kind_of(path).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &path.display().to_string()))?;
    // Opened once: each open reads the archive directory, and the guard used to open it again.
    let opened = match kind {
        Kind::Zip => own_zip(path, opts),
        Kind::SevenZ => own_archive(path, opts)?,
        _ => None,
    };
    match kind {
        Kind::Zip if opened.is_some() => opened.unwrap().verify_password().map_err(own::map_err),
        Kind::Zip => {
            if opts.pw().is_none() {
                return Err(PasswordError::Required.into());
            }
            let mut za = zip::ZipArchive::new(BufReader::new(open_source(path)?)).context(crate::tr::tr("Zip dosyası okunamadı"))?;
            let pw = zip_password(&mut za, opts).unwrap_or_default();
            for i in 0..za.len() {
                if !za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?.encrypted() {
                    continue;
                }
                let mut f = match za.by_index_decrypt(i, &pw) {
                    Ok(f) => f,
                    Err(zip::result::ZipError::InvalidPassword) => return Err(PasswordError::Wrong.into()),
                    Err(e) => return Err(e).context(crate::tr::tr("Zip girdisi okunamadı")),
                };
                let mut buf = [0u8; 4096];
                return match f.read(&mut buf) {
                    Ok(_) => Ok(()),
                    Err(_) => Err(PasswordError::Wrong.into()),
                };
            }
            Ok(())
        }
        Kind::Rar => rar::check_password(path, opts),
        Kind::SevenZ if opened.is_some() => opened.unwrap().verify_password().map_err(own::map_err),
        _ => list_with(path, opts).map(|_| ()),
    }
}

fn gzip_isize(path: &Path) -> Option<u64> {
    let mut f = open_source(path).ok()?;
    f.seek(SeekFrom::End(-4)).ok()?;
    let mut b = [0u8; 4];
    f.read_exact(&mut b).ok()?;
    Some(u32::from_le_bytes(b) as u64)
}

fn single_name(path: &Path) -> String {
    let n = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    own_name(split_name(&n).0).unwrap_or_else(|| "çıktı".to_string())
}

fn map_7z(e: sevenz_rust2::Error) -> anyhow::Error {
    anyhow::Error::new(e).context(crate::tr::tr("7z arşivi okunamadı"))
}

// ---------------------------------------------------------------- extract

struct Extractor<'a> {
    dest: &'a Path,
    progress: &'a mut dyn FnMut(Progress),
    cancelled: &'a dyn Fn() -> bool,
    total: u64,
    done: u64,
    /// When set, progress is measured in compressed bytes read from the archive file.
    packed: Option<Rc<Cell<u64>>>,
    stats: ExtractStats,
    buf: Vec<u8>,
    last_emit: u64,
    /// Set when reading from the archive (not writing to disk) failed.
    read_failed: bool,
    only: Only,
    /// [`Options::max_bytes`], and what the finished members wrote.
    max: u64,
    written_all: u64,
    mark: zone::Mark,
    /// A folder of the archive whose name was taken in the destination by a link, and the free name it is made under instead (both
    /// relative to `dest`): see [`Extractor::unlinked`].
    relinked: std::collections::HashMap<PathBuf, PathBuf>,
    links: links::Links,
    /// Members left out by the collision choice made before extraction (issue 5103).
    collision: collision::CollisionFilter,
    /// Big files go past the file cache (see `direct`).
    direct: bool,
    /// Folders this extraction already made: the next file in one does not ask the system to make it again
    /// (the parallel writer remembers them the same way, see `parwrite`).
    made: HashSet<PathBuf>,
    /// The folder made last. Files usually come folder by folder, so this answers without hashing the path.
    made_last: Option<PathBuf>,
}

impl<'a> Extractor<'a> {
    fn new(
        dest: &'a Path,
        total: u64,
        packed: Option<Rc<Cell<u64>>>,
        progress: &'a mut dyn FnMut(Progress),
        cancelled: &'a dyn Fn() -> bool,
    ) -> Self {
        Extractor {
            dest,
            progress,
            cancelled,
            total,
            done: 0,
            packed,
            stats: ExtractStats::default(),
            buf: vec![0u8; CHUNK],
            last_emit: 0,
            read_failed: false,
            only: Only::default(),
            max: MAX_BYTES.with(|m| m.get()),
            mark: MARK.with(|m| m.borrow().clone()),
            written_all: 0,
            relinked: std::collections::HashMap::new(),
            links: links::Links::default(),
            collision: collision::CollisionFilter::default(),
            direct: direct::wanted(dest),
            made: HashSet::new(),
            made_last: None,
        }
    }

    /// Makes `dir` and the folders above it, with the quarantine mark on the new ones, unless this
    /// extraction already made it (`force` makes it anyway). Answers whether the call was skipped, so a
    /// file that then cannot be made (its folder was deleted under it) can ask again for real.
    fn make_dir(&mut self, dir: &Path, force: bool) -> Result<bool> {
        if !force && (self.made_last.as_deref() == Some(dir) || self.made.contains(dir)) {
            if self.made_last.as_deref() != Some(dir) {
                self.made_last = Some(dir.to_path_buf());
            }
            return Ok(true);
        }
        quarantine::create_dir_all(&self.mark, dir).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &dir.display().to_string()))?;
        // the folders above it were made or found by that call too, down to the destination
        self.made.insert(dir.to_path_buf());
        let mut up = dir.parent();
        while let Some(p) = up {
            if !p.starts_with(self.dest) {
                break;
            }
            self.made.insert(p.to_path_buf());
            if p == self.dest {
                break;
            }
            up = p.parent();
        }
        self.made_last = Some(dir.to_path_buf());
        Ok(false)
    }

    /// `rel` with every folder that a link already holds in the destination made under a free name instead: see [`unlinked`].
    fn unlinked(&mut self, rel: &Path, last: bool) -> Result<PathBuf> {
        unlinked(self.dest, rel, last, &mut self.relinked)
    }

    fn only(mut self, only: Only) -> Self {
        self.only = only;
        self
    }

    fn collision(mut self, collision: collision::CollisionFilter) -> Self {
        self.collision = collision;
        self
    }

    fn emit(&mut self, current: &str, force: bool) {
        let done = self.packed.as_ref().map_or(self.done, |c| c.get());
        if force || done.saturating_sub(self.last_emit) >= 128 * 1024 || done >= self.total {
            self.last_emit = done;
            (self.progress)(Progress { done_bytes: done, total_bytes: self.total, current: current.to_string() });
        }
    }

    fn check_cancel(&self) -> Result<()> {
        if (self.cancelled)() { Err(Cancelled.into()) } else { Ok(()) }
    }

    fn dir(&mut self, rel: &Path, display: &str, order: Option<usize>, mode: Option<u32>, mtime: Option<SystemTime>) -> Result<()> {
        self.check_cancel()?;
        if !self.only.wants(rel) || !self.collision.admits(rel, true, order) {
            return Ok(());
        }
        let target = self.dest.join(self.unlinked(rel, true)?);
        // (a folder that is there already keeps its permissions and its date; Windows sets neither, so it does not look at every folder)
        let new = cfg!(not(windows)) && (mode.is_some() || mtime.is_some()) && fs::symlink_metadata(&target).is_err();
        // (a folder found missing above is made even if this extraction made it before: it was deleted since)
        self.make_dir(&target, new)?;
        if new && let Ok(made) = File::open(&target) {
            links::set_mode(&made, mode);
            self.links.folder(target, mtime);
        }
        self.stats.dirs += 1;
        self.emit(display, false);
        Ok(())
    }

    /// Keeps a link for [`Extractor::finish`]; `r` has what it points to, `size` bytes.
    fn link(&mut self, rel: &Path, display: &str, size: u64, r: &mut dyn Read) -> Result<()> {
        self.check_cancel()?;
        if !self.only.wants(rel) {
            return Ok(());
        }
        if !links::can_make(size) {
            self.stats.skipped += 1;
            return Ok(());
        }
        let mut to = Vec::new();
        if let Err(e) = r.take(size).read_to_end(&mut to) {
            self.read_failed = true;
            return Err(anyhow::Error::new(e).context(crate::tr::tr("Arşiv girdisi okunamadı: {display}").replace("{display}", display)));
        }
        self.written_all = self.written_all.saturating_add(size);
        if self.written_all > self.max {
            return Err(too_big());
        }
        self.links.add(rel.to_path_buf(), to);
        Ok(())
    }

    /// Writes `second` with the content of `of`, a file this extraction wrote under its own name.
    fn copy_as(&mut self, of: &Path, second: SecondName) -> Result<()> {
        let from = self.dest.join(self.unlinked(of, false)?);
        let mut f = File::open(&from).with_context(|| crate::tr::tr("Dosya açılamadı: {path}").replace("{path}", &from.display().to_string()))?;
        let size = f.metadata()?.len();
        self.file(&second.rel, &second.name, &mut f, size, second.mtime, None, second.mode)
    }

    /// Every file is written: the links are made, and the extraction is over.
    fn finish(mut self) -> Result<ExtractStats> {
        std::mem::take(&mut self.links).make(self.dest, &self.only, &self.mark, &mut self.relinked, &mut self.stats)?;
        self.emit("", true);
        Ok(self.stats)
    }

    /// `size`: the member's size as the archive states it (`u64::MAX` when unknown).
    fn file(
        &mut self,
        rel: &Path,
        display: &str,
        r: &mut dyn Read,
        size: u64,
        mtime: Option<SystemTime>,
        order: Option<usize>,
        mode: Option<u32>,
    ) -> Result<()> {
        self.check_cancel()?;
        if !self.only.wants(rel) || !self.collision.admits(rel, false, order) {
            // Read past it in chunks. Some readers expect each member to be consumed.
            // WHY (issue 1951): one copy to the sink never asked about cancel. Copying
            // one member out of a solid archive could decode a huge skipped member
            // first and both cancel buttons looked dead for all of it.
            loop {
                self.check_cancel()?;
                let k = r.read(&mut self.buf).with_context(|| crate::tr::tr("Arşiv girdisi okunamadı: {display}").replace("{display}", &display.to_string()))?;
                if k == 0 {
                    break;
                }
            }
            return Ok(());
        }
        let at = self.dest.join(self.unlinked(rel, false)?);
        let (wanted, over) = self.only.settle(rel, at);
        let mut folder_skipped = match wanted.parent() {
            Some(parent) => self.make_dir(parent, false)?,
            None => false,
        };
        // Never overwrite: pick a free name; create_new closes the race window.
        let yields_name = self.collision.file_yields_name(rel);
        let next_free = |p: &Path| if yields_name { numbered_path(p, true) } else { unique_path(p, true) };
        let mut target = next_free(&wanted);
        let mut out = loop {
            match direct::Out::create_new(&target, size, self.direct, CHUNK) {
                Ok(f) => break f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    // (every free name taken: the same one again would loop for ever, a private security report)
                    let next = next_free(&wanted);
                    if next == target {
                        return Err(e).with_context(|| crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &target.display().to_string()));
                    }
                    target = next;
                }
                // The folder was not asked about above, because this extraction made it before. If it is
                // gone now (deleted, or a file put in its place), make it for real once and try again:
                // that is what asking before every file did, and its error is the one reported.
                Err(_) if folder_skipped => {
                    folder_skipped = false;
                    if let Some(parent) = wanted.parent() {
                        self.make_dir(parent, true)?;
                    }
                }
                Err(e) => return Err(e).with_context(|| crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &target.display().to_string())),
            }
        };
        let mode = quarantine::file(&self.mark, out.file(), mode);
        let over = over && target != wanted;
        if target != wanted && !over {
            self.stats.renamed += 1;
        }
        self.emit(display, true);
        let res = (|| -> Result<u64> {
            let w = &mut out;
            let mut n = 0u64;
            loop {
                self.check_cancel()?;
                let k = match r.read(&mut self.buf) {
                    Ok(k) => k,
                    Err(e) => {
                        self.read_failed = true;
                        return Err(anyhow::Error::new(e).context(crate::tr::tr("Arşiv girdisi okunamadı: {display}").replace("{display}", &display.to_string())));
                    }
                };
                if k == 0 {
                    break;
                }
                w.write_all(&self.buf[..k]).with_context(|| crate::tr::tr("Yazılamadı: {path}").replace("{path}", &target.display().to_string()))?;
                n += k as u64;
                self.done += k as u64;
                if self.written_all.saturating_add(n) > self.max {
                    return Err(too_big());
                }
                self.emit(display, false);
            }
            let file = out.finish().with_context(|| crate::tr::tr("Yazılamadı: {path}").replace("{path}", &target.display().to_string()))?;
            zone::put(&self.mark, &target);
            if let Some(t) = mtime {
                timeconv::set_times(&file, t);
            }
            links::set_mode(&file, mode);
            Ok(n)
        })();
        match res.and_then(|n| if over { put_over(&target, &wanted).map(|_| n) } else { Ok(n) }) {
            Ok(n) => {
                self.written_all = self.written_all.saturating_add(n);
                self.stats.files += 1;
                self.stats.bytes += n;
                Ok(())
            }
            Err(e) => {
                let _ = fs::remove_file(&target); // partial file
                Err(e)
            }
        }
    }
}

/// Extracts `archive` into `dest_dir` (created if missing). See the module docs for the
/// path-safety and existing-file policy. `progress` is invoked from the calling thread,
/// roughly every 128 KiB; `cancelled` is polled between chunks (partial file is removed and
/// an error downcastable to [`Cancelled`] is returned).
pub fn extract(
    archive: &Path,
    dest_dir: &Path,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    extract_with(archive, dest_dir, &Options::default(), progress, cancelled)
}

/// [`extract`] with options (password). Encrypted archives without / with a wrong password fail
/// with a [`PasswordError`] (the first encrypted entry is probed up front, so normally nothing
/// is written).
pub fn extract_with(
    archive: &Path,
    dest_dir: &Path,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    // Nobody is asked here: both sides stay, and a file that meets a folder of its name takes a number. Without the plan it was up
    // to the order (and to which thread was first): the file took the name, and the folder ended it all with "File exists".
    let filter = members_that_meet(archive, dest_dir, opts)
        .filter(|m| !m.conflicts.is_empty())
        .map(|m| collision::CollisionFilter::for_choice(&m.conflicts, CollisionChoice::KeepBoth, m.case_insensitive))
        .unwrap_or_default();
    extract_with_plan(archive, dest_dir, opts, &filter, progress, cancelled)
}

/// The members of an archive whose names are one and the same on the destination (issue 5103).
struct Meeting {
    /// The listing they were found in, with each member's place in the archive.
    stored: Vec<(usize, ArchiveEntry)>,
    conflicts: Vec<CaseConflict>,
    /// The destination's rule the conflicts were found with; the filter needs the same.
    case_insensitive: bool,
}

/// `None` where the archive cannot be listed without decoding it (tar and single-file streams stay single-pass), or not at all:
/// the extraction then says why.
fn members_that_meet(archive: &Path, into: &Path, opts: &Options) -> Option<Meeting> {
    let kind = kind_of(archive)?;
    if is_tar(kind) || matches!(kind, Kind::Gz | Kind::Xz | Kind::Zst | Kind::Bz2) {
        return None;
    }
    let stored = list_stored(archive, opts, &|| false).ok()?;
    let only = Only::new(opts);
    let related: Vec<(usize, &ArchiveEntry)> = stored
        .iter()
        .filter_map(|(order, e)| (!e.is_link && sanitize(&e.path).ok().flatten().is_some_and(|rel| only.wants(&rel))).then_some((*order, e)))
        .collect();
    let case_insensitive = folds_case(into);
    let conflicts = collision::plan_ordered(&related, case_insensitive);
    Some(Meeting { stored, conflicts, case_insensitive })
}

/// [`extract_with`] leaving out the members the caller's collision choice dropped (issue 5103).
fn extract_with_plan(
    archive: &Path,
    dest_dir: &Path,
    opts: &Options,
    collision: &collision::CollisionFilter,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    let kind = kind_of(archive).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &archive.display().to_string()))?;
    let mark = zone::of(archive, dest_dir);
    quarantine::create_dir_all(&mark, dest_dir).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &dest_dir.display().to_string()))?;
    // the limit for this extraction's writers, put back however it ends
    struct Limit(u64, zone::Mark);
    impl Drop for Limit {
        fn drop(&mut self) {
            MAX_BYTES.with(|m| m.set(self.0));
            MARK.with(|m| m.replace(self.1.take()));
        }
    }
    let _limit = Limit(MAX_BYTES.with(|m| m.replace(opts.max_bytes.unwrap_or(u64::MAX))), MARK.with(|m| m.replace(mark)));
    match kind {
        Kind::Zip => extract_zip(archive, dest_dir, opts, collision, progress, cancelled),
        Kind::SevenZ => extract_7z(archive, dest_dir, opts, collision, progress, cancelled),
        Kind::Rar => rar::extract(archive, dest_dir, opts, collision, progress, cancelled),
        Kind::Iso => iso::extract(archive, dest_dir, opts, collision, progress, cancelled),
        k if is_tar(k) => extract_tar(k, archive, dest_dir, opts, progress, cancelled),
        k => extract_single(k, archive, dest_dir, progress, cancelled),
    }
}

/// [`extract_with`] the smart way ([`smart_dest`]): returns the stats and the folder that then holds the result.
pub fn extract_smart_with(
    archive: &Path,
    into: &Path,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(ExtractStats, PathBuf)> {
    extract_asking(archive, into, Place::Smart, opts, &mut keep_both, progress, cancelled)
}

/// Asked about every file whose name is taken at once: an answer for each, or `None` to stop.
type Ask<'a> = &'a mut dyn FnMut(&[Clash]) -> Option<Vec<Taken>>;

fn keep_both(found: &[Clash]) -> Option<Vec<Taken>> {
    Some(vec![Taken::KeepBoth; found.len()])
}

/// Extracts `archive` into `into` as `place` says, and asks about the files whose names are taken there before it touches any of
/// them. Returns the stats and the folder that then holds the result.
pub fn extract_asking(
    archive: &Path,
    into: &Path,
    place: Place,
    opts: &Options,
    ask: Ask,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(ExtractStats, PathBuf)> {
    extract_asking_inner(archive, into, place, opts, ask, None, progress, cancelled)
}

/// [`extract_asking`] with a question before extraction about archive members that the destination
/// treats as the same name (issue 5103). `resolve` gets the collisions once, before anything is
/// written; its choice applies to the whole archive, and `None` cancels without writing.
///
/// Formats whose listing is cheap (zip, 7z, rar, iso) are preflighted; tar streams keep their old
/// single pass (nothing is overwritten there either). The password and existing-file questions
/// keep their old order and behavior.
pub fn extract_asking_planned(
    archive: &Path,
    into: &Path,
    place: Place,
    opts: &Options,
    ask: Ask,
    resolve: &mut dyn FnMut(&[CaseConflict]) -> Option<CollisionChoice>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(ExtractStats, PathBuf)> {
    extract_asking_inner(archive, into, place, opts, ask, Some(resolve), progress, cancelled)
}

fn extract_asking_inner(
    archive: &Path,
    into: &Path,
    place: Place,
    opts: &Options,
    ask: Ask,
    resolve: Option<&mut dyn FnMut(&[CaseConflict]) -> Option<CollisionChoice>>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(ExtractStats, PathBuf)> {
    let kind = kind_of(archive).with_context(|| crate::tr::tr("Desteklenmeyen arşiv türü: {path}").replace("{path}", &archive.display().to_string()))?;
    // Issue 5103: ask about archive-internal name collisions before writing anything. The listing is
    // reused for the existing-file question below; tar and single-file streams stay single-pass.
    let mut listed: Option<Vec<ArchiveEntry>> = None;
    let mut filter = collision::CollisionFilter::default();
    if let Some(m) = members_that_meet(archive, into, opts) {
        if !m.conflicts.is_empty() {
            // (without anyone to ask, both stay, as in `extract_with`)
            let choice = resolve.map_or(Some(CollisionChoice::KeepBoth), |ask| ask(&m.conflicts)).ok_or(Cancelled)?;
            filter = collision::CollisionFilter::for_choice(&m.conflicts, choice, m.case_insensitive);
        }
        listed = Some(without_dot_root(m.stored.into_iter().map(|(_, e)| e).collect()));
    }
    let own = own_dir(archive, into);
    let one_file = matches!(kind, Kind::Gz | Kind::Xz | Kind::Zst | Kind::Bz2);
    // nothing there that could hold a name: no need to look into the archive first
    let free = match place {
        Place::Named => fs::symlink_metadata(&own).is_err(),
        _ if one_file => fs::symlink_metadata(into.join(single_name(archive))).is_err(),
        Place::Folder => fs::read_dir(into).map_or(true, |mut d| d.next().is_none()),
        Place::Smart => false,
    };
    if free {
        let dest = if place == Place::Named { own } else { into.to_path_buf() };
        return Ok((extract_with_plan(archive, &dest, opts, &filter, progress, cancelled)?, dest));
    }
    // a tar's listing decodes all of it: a second pass as long as the extraction, with no progress and no cancel
    if is_tar(kind) || one_file {
        return extract_aside(archive, into, place, opts, &filter, ask, progress, cancelled);
    }
    // (a wrong password and the like: the extraction below reports it)
    let entries = listed.unwrap_or_else(|| list_with(archive, opts).unwrap_or_default());
    let (dest, result) = match place {
        Place::Folder => (into.to_path_buf(), into.to_path_buf()),
        Place::Named => (own.clone(), own.clone()),
        Place::Smart => match smart_dest(archive, into, &entries) {
            (d, r) if d == into => (d, r),
            _ => (own.clone(), own.clone()),
        },
    };
    let found = if dest == own && !is_folder(&own) { Vec::new() } else { clashes(&dest, &entries, &Only::new(opts)) };
    let taken = answers(found, ask)?;
    if dest == own && taken.is_empty() {
        let dest = named_dir(archive, into);
        return Ok((extract_with_plan(archive, &dest, opts, &filter, progress, cancelled)?, dest));
    }
    Ok((extract_with_plan(archive, &dest, &Options { taken, ..opts.clone() }, &filter, progress, cancelled)?, result))
}

/// Whether the disk `dest` is on takes names that differ only in case for one. Windows does. A Mac's disk does too unless it
/// was formatted case-sensitive, so it is asked: taken for case-sensitive, a file met the folder of that name and the
/// extraction ended with "File exists". `dest` may not be there yet: its nearest folder that is answers.
fn folds_case(dest: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        unsafe extern "C" {
            fn pathconf(path: *const std::ffi::c_char, name: std::ffi::c_int) -> std::ffi::c_long;
        }
        /// `_PC_CASE_SENSITIVE` of macOS' unistd.h: 1 case-sensitive, 0 not, -1 no answer.
        const CASE_SENSITIVE: std::ffi::c_int = 11;
        let here = dest.ancestors().find(|p| p.exists()).unwrap_or(Path::new("."));
        // SAFETY: a NUL-terminated path that lives through the call; pathconf only reads it.
        std::ffi::CString::new(here.as_os_str().as_bytes()).map_or(true, |p| unsafe { pathconf(p.as_ptr(), CASE_SENSITIVE) } != 1)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dest;
        cfg!(windows)
    }
}

/// A real folder, not a link to one.
fn is_folder(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// What `ask` says about the files found, by their path in the destination; without the ones that keep both.
fn answers(found: Vec<(PathBuf, Clash)>, ask: Ask) -> Result<HashMap<PathBuf, Taken>> {
    if found.is_empty() {
        return Ok(HashMap::new());
    }
    let (paths, found): (Vec<PathBuf>, Vec<Clash>) = found.into_iter().unzip();
    let given = ask(&found).ok_or(Cancelled)?;
    Ok(paths.into_iter().zip(given).filter(|(_, a)| *a != Taken::KeepBoth).collect())
}

/// The files of a listing whose names `dest` has already, with their paths in it. What lies behind a link there is never written to
/// (see [`unlinked`]), and a name the archive holds twice would replace its own file: neither is asked about. (Twice as they are
/// written: `x?.txt` and `x*.txt` are both `x_.txt` here.)
fn clashes(dest: &Path, entries: &[ArchiveEntry], only: &Only) -> Vec<(PathBuf, Clash)> {
    fn real(dest: &Path, dir: &Path, seen: &mut HashMap<PathBuf, bool>) -> bool {
        if dir.as_os_str().is_empty() {
            return true;
        }
        if let Some(&r) = seen.get(dir) {
            return r;
        }
        let r = real(dest, dir.parent().unwrap_or(Path::new("")), seen) && is_folder(&dest.join(dir));
        seen.insert(dir.to_path_buf(), r);
        r
    }
    let mut seen = HashMap::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    let entries: Vec<(&ArchiveEntry, PathBuf, String)> = entries
        .iter()
        .filter_map(|e| {
            let rel = sanitize(&e.path).ok().flatten()?;
            let key = only_norm(&rel.to_string_lossy(), false);
            Some((e, rel, key))
        })
        .collect();
    for (_, _, key) in &entries {
        *names.entry(key.clone()).or_default() += 1;
    }
    let mut found = Vec::new();
    for (e, rel, key) in entries {
        if e.is_dir || names[&key] != 1 || !only.wants(&rel) || !real(dest, rel.parent().unwrap_or(Path::new("")), &mut seen) {
            continue;
        }
        let there = dest.join(&rel);
        if fs::symlink_metadata(&there).is_ok_and(|m| m.is_file()) {
            found.push((rel, Clash { name: e.path.clone(), size: e.size, modified_ms: e.modified_ms, there }));
        }
    }
    found
}

/// The files under `from` whose names `to` has already; `rel` is the way from the top to both.
fn clashes_under(from: &Path, to: &Path, rel: &Path, found: &mut Vec<(PathBuf, Clash)>) -> Result<()> {
    for (src, is_dir) in children(from)? {
        let name = src.file_name().unwrap_or_default();
        let (rel, there) = (rel.join(name), to.join(name));
        let Ok(old) = fs::symlink_metadata(&there) else { continue };
        if is_dir && old.is_dir() {
            clashes_under(&src, &there, &rel, found)?;
        } else if !is_dir && old.is_file() {
            let new = fs::symlink_metadata(&src)?;
            let name = rel.to_string_lossy().replace('\\', "/");
            found.push((rel, Clash { name, size: new.len(), modified_ms: new.modified().map_or(0, mtime_ms), there }));
        }
    }
    Ok(())
}

/// The path with the name an answer gives it. A name that would leave the folder is not taken.
fn renamed_as(answer: Option<&Taken>, at: PathBuf) -> PathBuf {
    match answer {
        Some(Taken::As(name)) => match sanitize(name) {
            Ok(Some(n)) if n.components().count() == 1 => at.with_file_name(n),
            _ => at,
        },
        _ => at,
    }
}

/// Puts the finished file `new` in the place of `old`; again for a moment while another program holds one of them.
pub(crate) fn put_over(new: &Path, old: &Path) -> Result<()> {
    // Windows does not replace a read-only file (a copy clears the attribute too)
    #[cfg(windows)]
    if let Ok(m) = fs::symlink_metadata(old)
        // (a link is replaced itself: the file it leads to keeps its attribute)
        && !m.is_symlink()
        && let mut p = m.permissions()
        && p.readonly()
    {
        p.set_readonly(false);
        let _ = fs::set_permissions(old, p);
    }
    let mut tries = 0;
    loop {
        match fs::rename(new, old) {
            // (ERROR_SHARING_VIOLATION for the new one, ERROR_ACCESS_DENIED for the old one)
            Err(e) if cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32)) && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r.with_context(|| crate::tr::tr("Yazılamadı: {path}").replace("{path}", &old.display().to_string())),
        }
    }
}

/// [`extract_asking`] for what has to be unpacked to be known: once into a work folder in `into` (same drive), then moved into place.
fn extract_aside(
    archive: &Path,
    into: &Path,
    place: Place,
    opts: &Options,
    collision: &collision::CollisionFilter,
    ask: Ask,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<(ExtractStats, PathBuf)> {
    fs::create_dir_all(into).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &into.display().to_string()))?;
    let work = loop {
        let stamp = SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let w = into.join(format!(".rf-extract-{}-{stamp}", std::process::id()));
        match fs::create_dir(&w) {
            Ok(()) => break w,
            // (another archive being extracted into the same folder at the same moment)
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &w.display().to_string())),
        }
    };
    let res = extract_with_plan(archive, &work, opts, collision, progress, cancelled).and_then(|mut stats| {
        let result = place_work(&work, archive, into, place, ask, &mut stats)?;
        Ok((stats, result))
    });
    // stopped: where the result belongs is known only at the end, so what was written goes to the archive's own folder
    if res.is_err() && fs::remove_dir(&work).is_err() && work.exists() {
        let _ = place_dir(&work, &named_dir(archive, into), &mut 0);
    }
    res
}

/// Moves what `work` holds to where `place` puts it, after the question about names that are taken; returns the folder that holds the
/// result.
fn place_work(work: &Path, archive: &Path, into: &Path, place: Place, ask: Ask, stats: &mut ExtractStats) -> Result<PathBuf> {
    let top = children(work)?;
    let one_folder = top.len() == 1 && top[0].1;
    let one_file = top.iter().filter(|(_, dir)| !dir).count() == 1 && top.iter().all(|(p, dir)| !dir || children(p).is_ok_and(|c| c.is_empty()));
    let named = place == Place::Named || (place == Place::Smart && !one_folder && !one_file);
    let dest = if named { own_dir(archive, into) } else { into.to_path_buf() };
    let mut found = Vec::new();
    if !named || is_folder(&dest) {
        clashes_under(work, &dest, Path::new(""), &mut found)?;
    }
    let taken: HashMap<PathBuf, Taken> = match answers(found, ask) {
        Ok(a) => a.into_iter().map(|(rel, a)| (dest.join(rel), a)).collect(),
        // stopped at the question: nothing was put in place, and nothing stays behind
        Err(e) => {
            let _ = fs::remove_dir_all(work);
            return Err(e);
        }
    };
    if named && taken.is_empty() {
        return place_dir(work, &dest, &mut stats.renamed);
    }
    let mut landed = Vec::new();
    let placed = move_into(work, &dest, &taken, &mut stats.renamed, &mut landed);
    // (also when it stopped half way: what is there stays)
    let out = recheck_links(&dest, &landed);
    stats.files -= out.min(stats.files);
    stats.skipped += out;
    let placed = placed?;
    let _ = fs::remove_dir(work);
    Ok(match placed.as_slice() {
        [folder] if place == Place::Smart && one_folder => folder.clone(),
        _ => dest,
    })
}

/// The items in `dir`, each with whether it is a folder.
fn children(dir: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let read = || -> io::Result<Vec<(PathBuf, bool)>> { fs::read_dir(dir)?.map(|e| e.and_then(|e| Ok((e.path(), e.file_type()?.is_dir())))).collect() };
    read().with_context(|| crate::tr::tr("Klasör okunamadı: {path}").replace("{path}", &dir.display().to_string()))
}

/// Moves everything in `from` into `to` as an extraction does: folders merge, a taken name gets a free one unless `taken` (by the
/// path in `to`) says otherwise, no link is followed. `landed` gets every item it put somewhere, without the folders that were there.
fn move_into(from: &Path, to: &Path, taken: &HashMap<PathBuf, Taken>, renamed: &mut u64, landed: &mut Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let mut placed = Vec::new();
    for (src, is_dir) in children(from)? {
        let dst = to.join(src.file_name().unwrap_or_default());
        let answer = taken.get(&dst);
        let at = if answer == Some(&Taken::Skip) {
            let _ = fs::remove_file(&src);
            continue;
        } else if answer == Some(&Taken::Replace) {
            put_over(&src, &dst)?;
            dst
        } else if !is_dir {
            let dst = renamed_as(answer, dst);
            let at = rename_free(&src, &dst, true).with_context(|| crate::tr::tr("Dosya oluşturulamadı: {path}").replace("{path}", &dst.display().to_string()))?;
            *renamed += u64::from(at != dst);
            at
        } else if fs::symlink_metadata(&dst).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
            move_into(&src, &dst, taken, renamed, landed)?;
            let _ = fs::remove_dir(&src);
            placed.push(dst);
            continue;
        } else {
            // (a file or a link holds the name: a free one)
            place_dir(&src, &dst, renamed)?
        };
        landed.push(at.clone());
        placed.push(at);
    }
    Ok(placed)
}

/// Puts the folder `from` at `to` or a free name after it; item by item when Windows refuses the rename (a file in it is open).
fn place_dir(from: &Path, to: &Path, renamed: &mut u64) -> Result<PathBuf> {
    if let Ok(at) = rename_free(from, to, false) {
        return Ok(at);
    }
    let at = unique_path(to, false);
    fs::create_dir(&at).with_context(|| crate::tr::tr("Klasör oluşturulamadı: {path}").replace("{path}", &at.display().to_string()))?;
    move_into(from, &at, &HashMap::new(), renamed, &mut Vec::new())?;
    let _ = fs::remove_dir(from);
    Ok(at)
}

/// Renames `from` to `to`, or to the first free name after it (`a (2).txt`) when that is taken; never over anything.
fn rename_free(from: &Path, to: &Path, keep_ext: bool) -> io::Result<PathBuf> {
    let mut target = unique_path(to, keep_ext);
    loop {
        match rename_new(from, &target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                // (taken since unique_path looked; the same name again would loop for ever)
                let next = unique_path(to, keep_ext);
                if next == target {
                    return Err(e);
                }
                target = next;
            }
            Err(e) => return Err(e),
        }
    }
}

/// `fs::rename`, failing with `AlreadyExists` where that would replace a file (on Windows it does).
#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
    use windows::core::PCWSTR;
    // `\\?\` so a path past MAX_PATH works (Windows then takes the path as written: no `/`)
    let wide = |p: &Path| -> Vec<u16> {
        let s: Vec<u16> = p.as_os_str().encode_wide().map(|c| if c == u16::from(b'/') { u16::from(b'\\') } else { c }).collect();
        let (prefix, skip) = if !p.is_absolute() || s.starts_with(&[92, 92, 63, 92]) {
            ("", 0)
        } else if s.starts_with(&[92, 92]) {
            (r"\\?\UNC", 1)
        } else {
            (r"\\?\", 0)
        };
        prefix.encode_utf16().chain(s[skip..].iter().copied()).chain([0]).collect()
    };
    let (a, b) = (wide(from), wide(to));
    let mut tries = 0;
    loop {
        // (no flags: never over an existing name, never a copy to another drive)
        match unsafe { MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)) } {
            Ok(()) => return Ok(()),
            // a file another program has open without letting it move (ERROR_SHARING_VIOLATION): again a moment later
            Err(e) if e.code().0 & 0xFFFF == 32 && tries < 10 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(io::Error::from_raw_os_error(e.code().0 & 0xFFFF)),
        }
    }
}

#[cfg(not(windows))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // two jobs that end at once must not both find the name free
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

fn extract_zip(
    archive: &Path,
    dest: &Path,
    opts: &Options,
    collision: &collision::CollisionFilter,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    // Our own decoder when it can do the whole archive: parallel, low priority.
    if let Some(a) = own_zip(archive, opts) {
        if a.needs_password() {
            a.verify_password().map_err(own::map_err)?;
        }
        return own::extract(a, false, Some(archive), dest, &Only::new(opts), collision, progress, cancelled);
    }
    let mut za = zip::ZipArchive::new(BufReader::new(open_source(archive)?)).context(crate::tr::tr("Zip dosyası okunamadı"))?;
    let names = names::Names::of_zip(&mut za);
    // Validate every name first so a hostile archive writes nothing at all.
    let mut total = 0u64;
    let mut first_encrypted = None;
    for i in 0..za.len() {
        let f = za.by_index_raw(i).context(crate::tr::tr("Zip girdisi okunamadı"))?;
        sanitize(&names.name(f.name_raw(), f.name().context(crate::tr::tr("Zip girdi adı çözülemedi"))?))?;
        if f.encrypted() && !f.is_dir() && first_encrypted.is_none() {
            first_encrypted = Some(i);
        }
        total = total.saturating_add(f.size());
    }
    let pw = zip_password(&mut za, opts);
    let pw = pw.as_ref().map(|p| p.as_slice());
    if let Some(i) = first_encrypted {
        // Up-front password probe: opening the entry verifies the password check value.
        let Some(pw) = pw else { return Err(PasswordError::Required.into()) };
        zip_open(&mut za, i, Some(pw))?;
    }
    let mut ex = Extractor::new(dest, total, None, progress, cancelled).only(Only::new(opts)).collision(collision.clone());
    for i in 0..za.len() {
        let mut f = zip_open(&mut za, i, pw)?;
        let name = names.name(f.name_raw(), f.name().context(crate::tr::tr("Zip girdi adı çözülemedi"))?).into_owned();
        let Some(rel) = sanitize(&name)? else { continue };
        let encrypted = f.encrypted();
        let mode = f.unix_mode().and_then(|m| links::mode_of(u64::from(m) << 16));
        let r = if f.is_symlink() {
            let size = f.size();
            ex.link(&rel, &name, size, &mut f)
        } else if f.is_dir() {
            ex.dir(&rel, &name, Some(i), mode, zip_mtime(f.last_modified()))
        } else {
            let mt = zip_mtime(f.last_modified());
            let size = f.size();
            ex.file(&rel, &name, &mut f, size, mt, Some(i), mode)
        };
        if let Err(e) = r {
            // ZipCrypto's check byte lets 1 in 256 wrong passwords through: the CRC then fails.
            return Err(if encrypted && ex.read_failed { PasswordError::Wrong.into() } else { e });
        }
    }
    ex.finish()
}

/// The archive through our own decoder when it can do all of it; password problems come
/// back as [`PasswordError`] (archives with encrypted names need the password to open).
fn own_archive(path: &Path, opts: &Options) -> Result<Option<rarchive::Archive>> {
    match rarchive::Archive::open_with_password(path, opts.pw()) {
        Ok(a) if a.can_extract() => Ok(Some(a)),
        Err(e @ (rarchive::Error::NeedPassword | rarchive::Error::BadPassword)) => Err(own::map_err(e)),
        _ => Ok(None),
    }
}

/// An archive's members as listed by our own reader.
fn own_entries(a: &rarchive::Archive) -> Vec<ArchiveEntry> {
    let names = names::Names::of(a);
    a.entries()
        .iter()
        .map(|e| ArchiveEntry {
            path: names.of_entry(e),
            size: e.size,
            packed: e.packed_size,
            is_dir: e.is_dir,
            modified_ms: own::mtime(e).map_or(0, mtime_ms),
            encrypted: e.encrypted,
            is_link: e.is_link,
        })
        .collect()
}

/// The ZIP through our own decoder, when it can do all of it (split and spanned sets
/// included; unsupported methods / encryption go through the zip crate).
fn own_zip(path: &Path, opts: &Options) -> Option<rarchive::Archive> {
    rarchive::Archive::open_with_password(path, opts.pw()).ok().filter(|a| a.can_extract() && !needs_other_bytes(a, path, opts))
}

/// Whether the password opens this ZIP only in one of the user's code pages (issue 6662). rarchive takes a text and reads it as UTF-8,
/// so such an archive is left to the `zip` crate, which takes bytes. A password that is wrong either way stays with rarchive.
fn needs_other_bytes(a: &rarchive::Archive, path: &Path, opts: &Options) -> bool {
    let Some(pw) = opts.pw().filter(|p| !p.is_ascii()) else { return false };
    // (a password that passes may have done so by chance, see `zip_password`)
    if !a.needs_password() || !matches!(a.verify_password(), Ok(()) | Err(rarchive::Error::BadPassword)) {
        return false;
    }
    let za = open_source(path).ok().and_then(|f| zip::ZipArchive::new(BufReader::new(f)).ok());
    za.is_some_and(|mut za| zip_password(&mut za, opts).is_some_and(|b| b.as_slice() != pw.as_bytes()))
}

/// The bytes of the password for this ZIP: those that open its first protected file, UTF-8 when none does ([`names::password_bytes`]).
/// The old encryption (ZipCrypto) checks a single byte, so in one archive of 256 a wrong reading passes as well. Then the next protected
/// files decide, as far as needed, and when all of them leave more than one reading, the contents of the smallest.
fn zip_password<R: Read + Seek>(za: &mut zip::ZipArchive<R>, opts: &Options) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let mut all: Vec<_> = names::password_bytes(opts.pw()?).into_iter().map(zeroize::Zeroizing::new).collect();
    if all.len() == 1 {
        return all.pop();
    }
    let mut files: Vec<usize> = (0..za.len()).filter(|&i| za.by_index_data(i).is_ok_and(|f| f.encrypted() && !f.is_dir())).collect();
    for (n, &i) in files.iter().enumerate() {
        let fits: Vec<bool> = all.iter().map(|b| za.by_index_decrypt(i, b).is_ok()).collect();
        if fits.contains(&true) {
            let mut fits = fits.into_iter();
            all.retain(|_| fits.next() == Some(true));
        } else if n == 0 {
            return Some(all.swap_remove(0));
        }
        // (AES checks two bytes and needs no second look)
        let aes = |f: zip::read::ZipFile<R>| f.extra_data_fields().any(|x| matches!(x, zip::ExtraField::AeXEncryption(_)));
        if all.len() == 1 || za.by_index_raw(i).is_ok_and(aes) {
            return Some(all.swap_remove(0));
        }
    }
    // As much of a large file as is read here: packed data does not unpack that far with a wrong password, data that is only stored may.
    const ENOUGH: u64 = 16 << 20;
    let size = |i: &usize| za.by_index_data(*i).map_or(0, |f| f.size());
    files.retain(|i| size(i) > 0);
    let smallest = files.into_iter().min_by_key(size);
    let right = smallest.and_then(|i| {
        all.iter().position(|b| za.by_index_decrypt(i, b).is_ok_and(|f| io::copy(&mut f.take(ENOUGH), &mut io::sink()).is_ok()))
    });
    Some(all.swap_remove(right.unwrap_or(0)))
}

/// Opens one zip entry, decrypting when needed; password problems become [`PasswordError`].
fn zip_open<'a, R: Read + Seek>(
    za: &'a mut zip::ZipArchive<R>,
    i: usize,
    pw: Option<&[u8]>,
) -> Result<zip::read::ZipFile<'a, R>> {
    let res = match pw {
        Some(p) => za.by_index_decrypt(i, p),
        None => za.by_index(i),
    };
    res.map_err(|e| match e {
        zip::result::ZipError::InvalidPassword => PasswordError::Wrong.into(),
        zip::result::ZipError::UnsupportedArchive(m) if m == zip::result::ZipError::PASSWORD_REQUIRED => {
            PasswordError::Required.into()
        }
        e => anyhow::Error::new(e).context(crate::tr::tr("Zip girdisi okunamadı")),
    })
}

fn extract_7z(
    archive: &Path,
    dest: &Path,
    opts: &Options,
    collision: &collision::CollisionFilter,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    if let Some(a) = own_archive(archive, opts)? {
        if a.needs_password() {
            a.verify_password().map_err(own::map_err)?;
        }
        return own::extract(a, false, None, dest, &Only::new(opts), collision, progress, cancelled);
    }
    let ar = open_7z_archive(archive, opts)?;
    let encrypted = sz_is_encrypted(&ar);
    if encrypted && opts.pw().is_none() {
        return Err(PasswordError::Required.into());
    }
    let mut reader = sevenz_rust2::ArchiveReader::from_archive(ar, open_source(archive)?, sz_password(opts));
    // The callback visits blocks (then empty members), not necessarily in listing order. Its
    // entry points into `archive.files`, so recover the archive position there for
    // KeepFirst / KeepLast among identical duplicate names (issue 5103).
    let file_order: std::collections::HashMap<usize, usize> = reader
        .archive()
        .files
        .iter()
        .enumerate()
        .map(|(i, e)| (e as *const _ as usize, i))
        .collect();
    let mut total = 0u64;
    for e in &reader.archive().files {
        sanitize(&e.name)?;
        if !e.is_directory {
            total = total.saturating_add(e.size);
        }
    }
    let mut ex = Extractor::new(dest, total, None, progress, cancelled).only(Only::new(opts)).collision(collision.clone());
    let mut failure: Option<anyhow::Error> = None;
    let res = reader.for_each_entries(|e, r| {
        let mut step = || -> Result<()> {
            if e.is_anti_item {
                return Ok(());
            }
            let Some(rel) = sanitize(&e.name)? else { return Ok(()) };
            let order = file_order.get(&(e as *const _ as usize)).copied();
            let attributes = if e.has_windows_attributes { e.windows_attributes } else { 0 };
            let mode = links::mode_of(attributes.into());
            if attributes & REPARSE_POINT != 0 {
                ex.stats.skipped += 1;
            } else if cfg!(not(windows)) && links::is_link(attributes.into()) {
                ex.link(&rel, &e.name, e.size, r)?;
            } else if e.is_directory {
                ex.dir(&rel, &e.name, order, mode, nt_mtime(e))?;
            } else {
                ex.file(&rel, &e.name, r, e.size, nt_mtime(e), order, mode)?;
            }
            Ok(())
        };
        match step() {
            Ok(()) => Ok(true),
            Err(err) => {
                failure = Some(err);
                Ok(false)
            }
        }
    });
    if let Some(e) = failure {
        return Err(if encrypted && ex.read_failed { PasswordError::Wrong.into() } else { e });
    }
    res.map_err(|e| map_7z_pw(e, opts))?;
    ex.finish()
}

/// A name of a tar as its hard links are matched to it: `./a` is `a`. A name with no empty or dot
/// part is already that, so it is borrowed instead of made again for every file of a big tar.
fn tar_name(name: &str) -> Cow<'_, str> {
    if name.split('/').all(|c| !c.is_empty() && c != ".") {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(name.split('/').filter(|c| !c.is_empty() && *c != ".").collect::<Vec<_>>().join("/"))
    }
}

/// Gives the second names of files (`same`, in the order of the list) the size of their file: the tar has it only there. One that
/// leads to nothing in the tar stays in the list, where it can be deleted, as a link: it has no content.
fn size_second_names(out: &mut [(usize, ArchiveEntry)], same: Vec<(usize, Vec<u8>)>, names: &names::TarNames) {
    if same.is_empty() {
        return;
    }
    // Only a file a second name leads to needs its size kept: one hard link in a big tar used
    // to keep a size, under a fresh copy of the name, for every file in it.
    let same: Vec<(usize, String)> = same.into_iter().map(|(i, to)| (i, tar_name(&names.known(&to)).into_owned())).collect();
    let wanted: HashSet<&str> = same.iter().map(|(_, to)| to.as_str()).collect();
    let mut sizes: HashMap<String, u64> = HashMap::new();
    let mut at = 0;
    let mut early = Vec::new();
    for (i, e) in out.iter_mut() {
        if same.get(at).is_some_and(|s| s.0 == *i) {
            let to = &same[at].1;
            at += 1;
            match sizes.get(to.as_str()) {
                Some(&size) => e.size = size,
                None => {
                    early.push((*i, to.clone()));
                    continue;
                }
            }
        } else if e.is_dir || e.is_link {
            continue;
        }
        let name = tar_name(&e.path);
        if wanted.contains(name.as_ref()) {
            sizes.insert(name.into_owned(), e.size);
        }
    }
    for (i, to) in early {
        let e = &mut out[i].1;
        match sizes.get(&to) {
            Some(&size) => {
                e.size = size;
                let name = tar_name(&e.path);
                if wanted.contains(name.as_ref()) {
                    sizes.insert(name.into_owned(), size);
                }
            }
            None => e.is_link = true,
        }
    }
}

/// A file of a tar that is only another name for one written before (a hard link).
struct SecondName {
    rel: PathBuf,
    name: String,
    mtime: Option<SystemTime>,
    mode: Option<u32>,
}

fn extract_tar(
    kind: Kind,
    archive: &Path,
    dest: &Path,
    opts: &Options,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    let total = source_len(archive)?;
    let counter = Rc::new(Cell::new(0u64));
    let mut ex = Extractor::new(dest, total, Some(counter.clone()), progress, cancelled).only(Only::new(opts));
    let mut ar = tar::Archive::new(open_stream(kind, archive, counter.clone())?);
    // Files that are only another name for one written before (hard links: tar packs a file with two names once), each with that one.
    let mut same: Vec<(SecondName, PathBuf)> = Vec::new();
    // The files of the tar: the place, and whether it was written.
    let mut there: HashMap<PathBuf, (usize, bool)> = HashMap::new();
    // The file a second name stands for: another second name may lead to it.
    let mut stands_for: HashMap<PathBuf, PathBuf> = HashMap::new();
    let mut names = names::TarNames::default();
    // small files are written by a pool while the stream keeps decoding (see parwrite)
    let pw = parwrite::ParWriter::new(parwrite::threads(), direct::wanted(dest));
    let res = (|| -> Result<()> {
        for (at, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
            let mut e = e.and_then(holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
            pw.check()?;
            let name = names.name(&e.path_bytes());
            let t = e.header().entry_type();
            let mt = e.header().mtime().ok().and_then(tar_mtime);
            let mode = e.header().mode().ok().filter(|_| cfg!(not(windows)));
            if t.is_dir() {
                if let Some(rel) = sanitize(&name)? {
                    ex.dir(&rel, &name, None, mode, mt)?;
                }
            } else if t.is_file() || t.is_contiguous() || t.is_gnu_sparse() {
                let Some(rel) = sanitize(&name)? else { continue };
                // (the entry's own size: the header has none for a file over 8 GB in some tars, and only the packed one for a file with holes)
                let size = e.size();
                if !ex.only.wants(&rel) {
                    // not selected: the tar reader skips its data
                    there.insert(rel, (at, false));
                    continue;
                }
                there.insert(rel.clone(), (at, true));
                // (one that replaces a file is written below: the pool only writes new ones)
                if size <= parwrite::SMALL && !ex.only.settle(&rel, PathBuf::new()).1 {
                    ex.check_cancel()?;
                    let mut data = Vec::with_capacity(size as usize);
                    if let Err(err) = e.read_to_end(&mut data) {
                        ex.read_failed = true;
                        return Err(anyhow::Error::new(err).context(crate::tr::tr("Arşiv girdisi okunamadı: {name}").replace("{name}", &name.to_string())));
                    }
                    // the pool writes on other threads, so `max_bytes` (what keeps a crafted archive from filling TEMP for
                    // the preview) has to count these bytes here, together with the big members `Extractor` writes itself (which
                    // look at the same number: counted apart, a big member after many small ones went past the limit)
                    ex.written_all = ex.written_all.saturating_add(data.len() as u64);
                    if ex.written_all > ex.max {
                        return Err(too_big());
                    }
                    ex.emit(&name, false);
                    pw.submit(dest.join(ex.unlinked(&rel, false)?), data, mt, mode)?;
                } else {
                    ex.file(&rel, &name, &mut e, size, mt, None, mode)?;
                }
            } else if t.is_hard_link() {
                let Some(rel) = sanitize(&name)? else { continue };
                // (its target is the name of a file of the archive, not a path from where it is)
                let of = e.link_name_bytes().and_then(|to| sanitize(&names.known(&to)).ok().flatten()).unwrap_or_default();
                let of = stands_for.get(&of).cloned().unwrap_or(of);
                // (what `tar -c a a` writes for the second one)
                if of == rel {
                    continue;
                }
                if ex.only.wants(&rel) {
                    same.push((SecondName { rel: rel.clone(), name, mtime: mt, mode }, of.clone()));
                }
                stands_for.insert(rel, of);
            } else if t.is_symlink() {
                let Some(rel) = sanitize(&name)? else { continue };
                let to = e.link_name_bytes().unwrap_or_default();
                ex.link(&rel, &name, to.len() as u64, &mut &to[..])?;
            }
            // pax / GNU metadata entries are consumed by the tar crate itself.
        }
        Ok(())
    })();
    if res.is_err() {
        pw.abandon();
        drop(pw);
        return res.map(|_| ex.stats);
    }
    let (files, bytes, renamed) = pw.finish()?;
    ex.stats.files += files;
    ex.stats.bytes += bytes;
    ex.stats.renamed += renamed;
    // Copied, so that it works on every drive, and before any symbolic link is made. When a name was taken, the file at the target's
    // name may be somebody else's: then these are left out and counted, as they all were before.
    let own = ex.stats.renamed == 0;
    let mut again: HashMap<usize, Vec<SecondName>> = HashMap::new();
    for (second, of) in same {
        match there.get(&of) {
            Some((_, true)) if own => ex.copy_as(&of, second)?,
            Some((at, false)) => again.entry(*at).or_default().push(second),
            _ => ex.stats.skipped += 1,
        }
    }
    // Second names picked without the file they stand for: its content has gone by, so the tar is read again, as far as needed.
    while !again.is_empty() {
        ex.total = ex.total.saturating_add(total);
        let mut left: HashMap<usize, Vec<SecondName>> = HashMap::new();
        let mut ar = tar::Archive::new(open_stream(kind, archive, counter.clone())?);
        for (at, e) in ar.entries().context(crate::tr::tr("Tar okunamadı"))?.enumerate() {
            ex.check_cancel()?;
            let mut e = e.and_then(holes::Entry::new).context(crate::tr::tr("Tar girdisi okunamadı"))?;
            let Some(mut seconds) = again.remove(&at) else { continue };
            let first = seconds.remove(0);
            let (size, renamed) = (e.size(), ex.stats.renamed);
            ex.file(&first.rel, &first.name, &mut e, size, first.mtime, None, first.mode)?;
            if ex.stats.renamed == renamed {
                for second in seconds {
                    ex.copy_as(&first.rel, second)?;
                }
            } else if !seconds.is_empty() {
                // (the file at that name is somebody else's)
                left.insert(at, seconds);
            }
            if again.is_empty() {
                break;
            }
        }
        // (the archive was changed meanwhile)
        ex.stats.skipped += again.values().map(|s| s.len() as u64).sum::<u64>();
        again = left;
    }
    ex.finish()
}

fn extract_single(
    kind: Kind,
    archive: &Path,
    dest: &Path,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<ExtractStats> {
    let meta = fs::metadata(archive)?;
    let counter = Rc::new(Cell::new(0u64));
    let mut ex = Extractor::new(dest, source_len(archive)?, Some(counter.clone()), progress, cancelled);
    let mut s = open_stream(kind, archive, counter)?;
    let name = single_name(archive);
    let rel = sanitize(&name)?.context(crate::tr::tr("Geçersiz dosya adı"))?;
    ex.file(&rel, &name, &mut s, u64::MAX, meta.modified().ok(), None, None)?;
    ex.emit("", true);
    Ok(ex.stats)
}

// ---------------------------------------------------------------- compress

struct Item {
    path: PathBuf,
    name: String,
    is_dir: bool,
    size: u64,
    mtime: Option<SystemTime>,
    created: Option<SystemTime>,
    accessed: Option<SystemTime>,
    /// Unix file type and permission bits; 0 on Windows.
    mode: u32,
}

impl Item {
    fn is_link(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }

    /// The bytes to pack. ZIP and 7z hold a link as a file with its target in it.
    fn open(&self) -> io::Result<Box<dyn Read>> {
        if self.is_link() {
            let to = fs::read_link(&self.path)?;
            return Ok(Box::new(io::Cursor::new(to.into_os_string().into_encoded_bytes())));
        }
        Ok(Box::new(File::open(&self.path)?))
    }
}

#[cfg(windows)]
fn is_reparse(m: &fs::Metadata) -> bool {
    m.file_attributes() & REPARSE_POINT != 0
}

/// Off Windows the reparse-point counterpart is a symbolic link (callers pass `symlink_metadata`).
#[cfg(not(windows))]
fn is_reparse(m: &fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

#[cfg(windows)]
fn unix_mode(_: &fs::Metadata) -> u32 {
    0
}

#[cfg(not(windows))]
fn unix_mode(m: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(m)
}

fn collect(sources: &[PathBuf], skip: &[PathBuf]) -> Result<Vec<Item>> {
    let mut items = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    let skip_names: Vec<_> = skip.iter().filter_map(|p| p.file_name().map(|n| n.to_os_string())).collect();
    let skip_canon: Vec<PathBuf> = skip
        .iter()
        .filter_map(|p| Some(fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?)))
        .collect();
    // WHY (issue #8542): where letter case counts, a "Data.zip" beside the "data.zip" being written is a file of its own. Taken for the
    // archive itself, it was left out without a word.
    let folds = skip.first().is_some_and(|p| folds_case(p));
    let same = |a: &std::ffi::OsStr, b: &std::ffi::OsStr| if folds { a.eq_ignore_ascii_case(b) } else { a == b };
    let is_skipped = |p: &Path, m: &fs::Metadata| -> bool {
        // links and junctions are left out on Windows only; a link is packed even if it leads to the archive itself
        if is_reparse(m) {
            return cfg!(windows);
        }
        let Some(n) = p.file_name() else { return false };
        if !skip_names.iter().any(|s| same(s, n)) {
            return false;
        }
        fs::canonicalize(p).map(|c| skip_canon.iter().any(|s| same(s.as_os_str(), c.as_os_str()))).unwrap_or(false)
    };

    fn children_of(dir: &Path) -> Result<Vec<fs::DirEntry>> {
        let mut children: Vec<_> = fs::read_dir(dir)
            .and_then(|d| d.collect::<io::Result<_>>())
            .with_context(|| crate::tr::tr("Klasör okunamadı: {path}").replace("{path}", &dir.display().to_string()))?;
        children.sort_by_cached_key(|e| e.file_name());
        Ok(children)
    }

    // an explicit stack, in the same order the recursion walked: a very deep folder cannot overflow the call stack
    fn walk(dir: &Path, prefix: &str, items: &mut Vec<Item>, is_skipped: &dyn Fn(&Path, &fs::Metadata) -> bool) -> Result<()> {
        let mut stack: Vec<(String, std::vec::IntoIter<fs::DirEntry>)> = vec![(prefix.to_string(), children_of(dir)?.into_iter())];
        while let Some((prefix, children)) = stack.last_mut() {
            let Some(c) = children.next() else {
                stack.pop();
                continue;
            };
            let prefix = prefix.clone();
            let mut p = c.path();
            if misread(&c.file_name().to_string_lossy()) {
                p = exact(&p).into_owned();
            }
            let m = match fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| crate::tr::tr("Okunamadı: {path}").replace("{path}", &p.display().to_string())),
            };
            if is_skipped(&p, &m) {
                continue;
            }
            let name = format!("{prefix}/{}", c.file_name().to_string_lossy());
            if m.is_dir() {
                items.push(Item { path: p.clone(), name: name.clone(), is_dir: true, size: 0, mtime: m.modified().ok(), created: m.created().ok(), accessed: m.accessed().ok(), mode: unix_mode(&m) });
                let below = children_of(&p)?.into_iter();
                stack.push((name, below));
            } else if m.is_file() || is_reparse(&m) {
                items.push(Item { path: p, name, is_dir: false, size: m.len(), mtime: m.modified().ok(), created: m.created().ok(), accessed: m.accessed().ok(), mode: unix_mode(&m) });
            }
        }
        Ok(())
    }

    for src in sources {
        let src = &exact(src).into_owned();
        let m = fs::symlink_metadata(src).with_context(|| crate::tr::tr("Kaynak bulunamadı: {path}").replace("{path}", &src.display().to_string()))?;
        if is_skipped(src, &m) {
            continue;
        }
        let base = src.file_name().map(|n| n.to_string_lossy().into_owned()).context(crate::tr::tr("Geçersiz kaynak yolu"))?;
        // Unique top-level names so two sources called "a" do not collide inside the archive. (Where letter case counts, "README" and
        // "readme" are two names, as they are in a folder that is packed: one of them became "readme (2)", issue #8553.)
        let folds = folds_case(src);
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(if folds { name.to_lowercase() } else { name.clone() }) {
            let (stem, ext) = split_name(&base);
            name = format!("{stem} ({n}){ext}");
            n += 1;
        }
        if m.is_dir() {
            items.push(Item { path: src.clone(), name: name.clone(), is_dir: true, size: 0, mtime: m.modified().ok(), created: m.created().ok(), accessed: m.accessed().ok(), mode: unix_mode(&m) });
            walk(src, &name, &mut items, &is_skipped)?;
        } else if m.is_file() || is_reparse(&m) {
            items.push(Item { path: src.clone(), name, is_dir: false, size: m.len(), mtime: m.modified().ok(), created: m.created().ok(), accessed: m.accessed().ok(), mode: unix_mode(&m) });
        }
    }
    Ok(items)
}

struct CompressCtx<'a> {
    progress: &'a mut dyn FnMut(Progress),
    cancelled: &'a dyn Fn() -> bool,
    done: u64,
    total: u64,
    last_emit: u64,
    was_cancelled: bool,
    current: String,
}

impl CompressCtx<'_> {
    fn emit(&mut self, force: bool) {
        if force || self.done.saturating_sub(self.last_emit) >= 128 * 1024 || self.done >= self.total {
            self.last_emit = self.done;
            (self.progress)(Progress { done_bytes: self.done, total_bytes: self.total, current: self.current.clone() });
        }
    }
}

/// File reader that reports progress and honours cancellation.
struct Feed<'a, 'b> {
    file: Box<dyn Read>,
    ctx: &'a mut CompressCtx<'b>,
}

impl Read for Feed<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.ctx.cancelled)() {
            self.ctx.was_cancelled = true;
            return Err(io::Error::other("iptal"));
        }
        let n = self.file.read(buf)?;
        self.ctx.done += n as u64;
        self.ctx.emit(false);
        Ok(n)
    }
}

fn zstd_level(level: u32) -> i32 {
    [1, 3, 5, 7, 9, 11, 13, 15, 17, 19][level.min(9) as usize]
}

/// The zstd encoder a tar.zst is written through, for `level` 0 to 9.
fn zstd_encoder<W: Write>(out: W, level: u32) -> io::Result<zstd::Encoder<'static, W>> {
    let mut enc = zstd::Encoder::new(out, zstd_level(level))?;
    let _ = enc.long_distance_matching(level >= 7);
    // zstd's own worker threads (it compresses jobs of ~a few MB in parallel)
    let _ = enc.multithread(std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16) as u32);
    Ok(enc)
}

/// Creates `dest_archive` from files / folders. `level` is 0 (store / fastest) to 9 (smallest);
/// 5 is a good default. Folders are added recursively under their own name; symlinks are added as
/// links (on Windows, symlinks and junctions are skipped). If `dest_archive` already exists a free name (`x (2).zip`) is used —
/// see [`CompressStats::path`]. The archive is written to `<name>.rustyfiles.part` and renamed on success,
/// so cancellation or failure never leaves a truncated archive behind.
pub fn compress(
    sources: &[PathBuf],
    dest_archive: &Path,
    format: Format,
    level: u32,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<CompressStats> {
    compress_with(sources, dest_archive, format, level, &CompressOptions::default(), progress, cancelled)
}

/// Turns `archive` into a new archive of `format` beside it (the converter's step 1e: zip, 7z, tar.zst into one another), named after
/// it (`photos.zip` -> `photos.7z`, `photos (2).7z` when that is taken: no file is ever replaced). Written to `<name>.rustyfiles.part`, renamed
/// at the end. An archive with a password fails as its extraction does ([`PasswordError`]): it is not converted. A symbolic link stays
/// one; the second name of a file in a tar (a hard link) becomes a file with the same content, as when it is extracted.
pub fn convert(
    archive: &Path,
    format: Format,
    level: u32,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<Converted> {
    convert::convert(archive, format, level, progress, cancelled)
}

/// [`compress`] with options. With a password zip uses AES-256 and 7z uses AES-256 plus
/// header encryption (file names hidden); tar.zst cannot be encrypted and fails with
/// "Bu biçim parolayı desteklemiyor".
pub fn compress_with(
    sources: &[PathBuf],
    dest_archive: &Path,
    format: Format,
    level: u32,
    opts: &CompressOptions,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<CompressStats> {
    if sources.is_empty() {
        bail!(crate::tr::tr("Sıkıştırılacak öğe yok"));
    }
    let password = opts.password.as_deref().filter(|p| !p.is_empty());
    if password.is_some() && !format.encrypts() {
        bail!(crate::tr::tr("Bu biçim parolayı desteklemiyor"));
    }
    let dest_archive = &*exact(dest_archive);
    let level = level.min(9);
    let volume = opts.volume_size.filter(|v| *v > 0);
    if let Some(parent) = dest_archive.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    // (held until the archive has its name or is gone: the part is named after it)
    let (final_path, _writing) = claim_path(dest_archive, volume.is_some());
    let part_path = part_path(&final_path);
    if volume.is_some() {
        volume::remove_leftover_parts(&final_path);
    }
    let items = collect(sources, &[final_path.clone(), part_path.clone()])?;
    let total: u64 = items.iter().map(|i| i.size).sum();
    let mut ctx = CompressCtx { progress, cancelled, done: 0, total, last_emit: 0, was_cancelled: false, current: String::new() };

    let mut part = match volume {
        Some(v) => Part::Split(volume::VolumeWriter::new(&final_path, v)?),
        None => Part::One(create_part(&part_path).with_context(|| crate::tr::tr("Oluşturulamadı: {path}").replace("{path}", &part_path.display().to_string()))?, part_path.clone()),
    };
    let res = match format {
        Format::Zip => write_zip(&items, &mut part, level, password, &mut ctx),
        Format::SevenZ => write_7z(&items, &mut part, level, password, opts.dict_size, &mut ctx),
        Format::TarZst => write_tar_zst(&items, &mut part, level, &mut ctx),
        Format::Tar => write_tar(&items, &mut part, &mut ctx),
        Format::TarGz => write_tar_gz(&items, &mut part, level, &mut ctx),
    };
    match res {
        Ok(()) => {
            let (path, archive_bytes) = match part {
                Part::One(file, _) => {
                    drop(file);
                    let archive_bytes = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
                    // The name chosen before packing may have been taken while the archive was being written.
                    let path = rename_free(&part_path, dest_archive, true)
                        .with_context(|| crate::tr::tr("Arşiv kaydedilemedi: {path}").replace("{path}", &final_path.display().to_string()))?;
                    (path, archive_bytes)
                }
                Part::Split(parts) => {
                    let archive_bytes = parts.len();
                    (parts.finish()?, archive_bytes)
                }
            };
            ctx.emit(true);
            Ok(CompressStats {
                path,
                files: items.iter().filter(|i| !i.is_dir).count() as u64,
                dirs: items.iter().filter(|i| i.is_dir).count() as u64,
                bytes: total,
                archive_bytes,
            })
        }
        Err(e) => {
            match part {
                Part::One(file, _) => {
                    drop(file);
                    let _ = fs::remove_file(&part_path);
                }
                Part::Split(parts) => parts.discard(),
            }
            if ctx.was_cancelled || (ctx.cancelled)() { Err(Cancelled.into()) } else { Err(e) }
        }
    }
}

/// The archives this process is writing now, each by the name it is to have.
static WRITING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Holds an archive's name for the job writing it; let go when dropped.
pub(crate) struct Writing(PathBuf);

impl Writing {
    /// `None` when another job is writing an archive of that name.
    fn claim(p: &Path) -> Option<Self> {
        let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
        // one folder can be reached by several paths, and most disks take "A.zip" and "a.zip" for one name
        let key = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()).join(p.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
        let mut all = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        if all.contains(&key) {
            return None;
        }
        all.push(key.clone());
        Some(Writing(key))
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        WRITING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
    }
}

/// A free name for a new archive (`x (2).zip` and so on when `x.zip` is taken; for a `split` one neither `x.zip` nor `x.zip.001`
/// may be there), which no other job is writing either: the file an archive is written into is named after it ([`part_path`]), and
/// a second job of the same name took the first one's for a leftover, removed it and wrote its own there.
pub(crate) fn claim_path(p: &Path, split: bool) -> (PathBuf, Option<Writing>) {
    let first = |p: &Path| {
        let mut s = p.as_os_str().to_os_string();
        s.push(".001");
        PathBuf::from(s)
    };
    let free = |p: &Path| fs::symlink_metadata(p).is_err() && (!split || fs::symlink_metadata(first(p)).is_err());
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = split_name(&name);
    let dir = p.parent().unwrap_or(Path::new(""));
    std::iter::once(p.to_path_buf())
        .chain((2..100_000u32).map(|n| dir.join(format!("{stem} ({n}){ext}"))))
        // (looked at once the name is held: the job that had it may have just finished, and its archive is there now)
        .find_map(|c| Writing::claim(&c).filter(|_| free(&c)).map(|w| (c, Some(w))))
        .unwrap_or_else(|| (p.to_path_buf(), None))
}

fn feed<'a, 'b>(item: &Item, ctx: &'a mut CompressCtx<'b>) -> Result<Feed<'a, 'b>> {
    ctx.current = item.name.clone();
    ctx.emit(true);
    let file = item.open().with_context(|| crate::tr::tr("Dosya açılamadı: {path}").replace("{path}", &item.path.display().to_string()))?;
    Ok(Feed { file, ctx })
}

/// The options the `zip` crate writes `item` with, before any encryption.
fn zip_options(item: &Item, level: u32) -> zip::write::SimpleFileOptions {
    use zip::write::SimpleFileOptions;
    let level = if item.is_link() { 0 } else { level };
    let method = if level == 0 { zip::CompressionMethod::Stored } else { zip::CompressionMethod::Deflated };
    let mut opts = SimpleFileOptions::default().compression_method(method);
    if level > 0 {
        opts = opts.compression_level(Some(level as i64));
    }
    if let Some(dt) = item.mtime.and_then(timeconv::systemtime_to_local_fields).and_then(|(y, mo, d, h, mi, s)| {
        zip::DateTime::from_date_and_time(y, mo, d, h, mi, s).ok()
    }) {
        opts = opts.last_modified_time(dt);
    }
    if !item.is_dir {
        opts = opts.large_file(item.size >= 0xFFFF_0000);
    }
    if item.mode != 0 {
        // (`unix_permissions` drops the file type, which is all that makes an entry a link)
        opts = opts.external_attributes((item.mode & 0o170777) << 16);
    }
    opts
}

fn zip_put<W: Write + Seek>(
    zw: &mut zip::ZipWriter<W>,
    item: &Item,
    level: u32,
    password: Option<&[u8]>,
    ctx: &mut CompressCtx,
) -> Result<()> {
    if (ctx.cancelled)() {
        ctx.was_cancelled = true;
        bail!("iptal");
    }
    let opts = zip_options(item, level);
    if item.is_dir {
        zw.add_directory(item.name.clone(), opts)?;
    } else {
        if let Some(pw) = password {
            let opts = opts.with_aes_encryption_bytes(zip::AesMode::Aes256, pw);
            zw.start_file(item.name.clone(), opts)?;
        } else {
            zw.start_file(item.name.clone(), opts)?;
        }
        let src = feed(item, ctx)?;
        io::copy(&mut BufReader::with_capacity(CHUNK, src), zw)
            .with_context(|| format!("Eklenemedi: {}", item.path.display()))?;
    }
    Ok(())
}

fn write_zip(items: &[Item], part: &mut Part, level: u32, password: Option<&str>, ctx: &mut CompressCtx) -> Result<()> {
    // our parallel writer; a password needs WinZip AES from the zip crate
    match password {
        None => zipwrite::write(items, part, level, ctx, false),
        Some(pw) => zipwrite::write_aes(items, part, level, pw, ctx),
    }
}

fn sz_content_methods(level: u32, password: Option<&str>) -> Vec<sevenz_rust2::EncoderConfiguration> {
    sz_content_methods_mt(level, password, false, None)
}

/// `mt`: LZMA2 in independent chunks on several threads (for big solid blocks).
fn sz_content_methods_mt(level: u32, password: Option<&str>, mt: bool, dict: Option<u64>) -> Vec<sevenz_rust2::EncoderConfiguration> {
    use sevenz_rust2::{EncoderConfiguration, EncoderMethod, encoder_options::*};
    let cfg = if level == 0 {
        EncoderConfiguration::new(EncoderMethod::COPY)
    } else {
        let dict = dict.map(|d| d.clamp(DICT_MIN, DICT_MAX));
        let mut opts = match sz_threads(level, dict) {
            (t, chunk) if mt && t > 1 => Lzma2Options::from_level_mt(level, t, chunk),
            _ => Lzma2Options::from_level(level),
        };
        if let Some(d) = dict {
            opts.set_dictionary_size(d as u32);
        }
        EncoderConfiguration::new(EncoderMethod::LZMA2).with_options(EncoderOptions::Lzma2(opts))
    };
    match password {
        // AES first, then the compressor (the order the sevenz-rust2 docs use); the header is
        // encrypted too (default), so names are hidden.
        Some(pw) => vec![AesEncoderOptions::new(pw.into()).into(), cfg],
        None => vec![cfg],
    }
}

fn sz_entry(item: &Item) -> sevenz_rust2::ArchiveEntry {
    use sevenz_rust2::{ArchiveEntry, NtTime};
    // built from what collecting already asked the disk, not asked again per entry; the same fields `from_path` set
    let mut e = if item.is_dir && !item.is_link() { ArchiveEntry::new_directory(&item.name) } else { ArchiveEntry::new_file(&item.name) };
    if !item.is_link() {
        if let Some(t) = item.created.and_then(|t| NtTime::try_from(t).ok()) {
            (e.creation_date, e.has_creation_date) = (t, true);
        }
        if let Some(t) = item.accessed.and_then(|t| NtTime::try_from(t).ok()) {
            (e.access_date, e.has_access_date) = (t, true);
        }
    }
    if let Some(t) = item.mtime.and_then(|t| NtTime::try_from(t).ok()) {
        (e.last_modified_date, e.has_last_modified_date) = (t, true);
    }
    // Always with attributes, as 7-Zip writes them: PeaZip knows a folder by them alone and showed ours as a file (issue 8716)
    e.has_windows_attributes = true;
    e.windows_attributes = if item.is_dir { 0x10 } else { 0x20 };
    if item.mode != 0 {
        // as 7-Zip does: the mode is the upper half of the Windows attributes, and 0x8000 says so
        e.windows_attributes |= (item.mode << 16) | 0x8000;
    }
    e
}

fn sz_put<W: Write + Seek>(sw: &mut sevenz_rust2::ArchiveWriter<W>, item: &Item, ctx: &mut CompressCtx) -> Result<()> {
    if (ctx.cancelled)() {
        ctx.was_cancelled = true;
        bail!("iptal");
    }
    let entry = sz_entry(item);
    if item.is_dir {
        sw.push_archive_entry::<&[u8]>(entry, None).map_err(|e| anyhow::Error::new(e).context("7z'ye eklenemedi"))?;
    } else {
        let src = feed(item, ctx)?;
        sw.push_archive_entry(entry, Some(src))
            .map_err(|e| anyhow::Error::new(e).context(format!("7z'ye eklenemedi: {}", item.path.display())))?;
    }
    Ok(())
}

/// A source file opened on its first read and closed at its end (a solid block takes the
/// readers of all its files up front: thousands of open handles otherwise). Reports
/// progress and honours cancellation from the calling thread.
struct LazySource<'a, 'b> {
    item: &'a Item,
    file: Option<Box<dyn Read>>,
    finished: bool,
    ctx: &'a std::cell::RefCell<&'a mut CompressCtx<'b>>,
}

impl Read for LazySource<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        {
            let mut c = self.ctx.borrow_mut();
            if (c.cancelled)() {
                c.was_cancelled = true;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "iptal"));
            }
        }
        if self.file.is_none() {
            let path = &self.item.path;
            let f = self.item.open().map_err(|e| io::Error::new(e.kind(), crate::tr::tr("Dosya açılamadı: {path}: {error}").replace("{path}", &path.display().to_string()).replace("{error}", &e.to_string())))?;
            self.file = Some(f);
            self.ctx.borrow_mut().current = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        }
        let n = self.file.as_mut().unwrap().read(buf)?;
        if n == 0 {
            self.file = None;
            self.finished = true;
        }
        let mut c = self.ctx.borrow_mut();
        c.done += n as u64;
        c.emit(false);
        Ok(n)
    }
}

/// LZMA2 threads and chunk size: 7-Zip-style, each chunk (4 × the dictionary, 32 MB at
/// least) is compressed on its own thread. The encoder needs ~11 × the dictionary per thread,
/// so the thread count keeps that near 1 GB.
fn sz_threads(level: u32, dict: Option<u64>) -> (u32, u64) {
    let dict: u64 = dict.unwrap_or([1 << 18, 1 << 20, 1 << 21, 1 << 22, 1 << 22, 1 << 23, 1 << 23, 1 << 24, 1 << 25, 1 << 26][level.min(9) as usize]);
    let chunk = (dict * 4).max(32 << 20);
    let per_thread = dict * 11 + chunk;
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get()) as u64;
    let threads = cores.min((1u64 << 30) / per_thread).clamp(1, 32);
    (threads as u32, chunk)
}

/// The 7z dictionary sizes a caller may ask for ([`CompressOptions::dict_size`]).
pub const DICT_MIN: u64 = 64 << 10;
pub const DICT_MAX: u64 = 1 << 30;

/// Files per solid block at most (bytes): one damaged block or one file to extract never
/// means decoding everything.
const SOLID_BLOCK: u64 = 1 << 30;

/// The file an archive is written into before it is renamed into place: `<archive>.rustyfiles.part`. The name says whose it is,
/// because [`create_part`] removes what it finds there: with a plain `<archive>.part`, a browser's unfinished download of that name
/// (or any file someone called so) was removed.
pub(crate) fn part_path(archive: &Path) -> PathBuf {
    let mut s = archive.as_os_str().to_os_string();
    s.push(".rustyfiles.part");
    PathBuf::from(s)
}

/// Opens the file an archive is written into before it is renamed into place ([`part_path`]). Its name can be known in advance, so
/// whoever can write to the folder could put a link there between our removal of a leftover and the open, and a plain create would
/// follow it and write over the file it points to (a private security report: a folder shared with others). A leftover (a crashed run's, or
/// such a link: removing a link removes the link, not what it points to) is removed, then the file is made new: an open that finds
/// anything at the name fails instead of following it.
pub(crate) fn create_part(part: &Path) -> std::io::Result<File> {
    let _ = fs::remove_file(part);
    fs::OpenOptions::new().write(true).create_new(true).open(part)
}

/// What [`compress_with`] writes an archive into before it gets its name: its `.part` file, or the parts it is split into.
pub(crate) enum Part {
    One(File, PathBuf),
    Split(volume::VolumeWriter),
}

impl Part {
    /// The file's name for messages: the `.part` file's, or the archive's for its parts.
    pub(crate) fn path(&self) -> &Path {
        match self {
            Part::One(_, path) => path,
            Part::Split(v) => v.path(),
        }
    }
}

impl Write for Part {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Part::One(f, _) => f.write(buf),
            Part::Split(v) => v.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Part::One(f, _) => f.flush(),
            Part::Split(v) => v.flush(),
        }
    }
}

impl Seek for Part {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        match self {
            Part::One(f, _) => f.seek(from),
            Part::Split(v) => v.seek(from),
        }
    }
}

/// The archive file under a 7z writer, refusing to be written to once Cancel was pressed. The LZMA2 encoder keeps several
/// chunks of 32 MB and more in flight on its threads, so all the sources can be read (the card at 100 %) while the last chunks
/// are still compressed inside `finish`; the readers' cancel check is never reached again then, and Cancel did nothing until
/// the end (issue 4195). A refused write ends the encoder at its next finished chunk.
struct CancelOnWrite<'a> {
    inner: &'a mut Part,
    cancelled: &'a dyn Fn() -> bool,
}

impl Write for CancelOnWrite<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("iptal"));
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Seek for CancelOnWrite<'_> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn write_7z(items: &[Item], part: &mut Part, level: u32, password: Option<&str>, dict: Option<u64>, ctx: &mut CompressCtx) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, SourceReader};
    let cancelled = ctx.cancelled;
    let out = CancelOnWrite { inner: part, cancelled };
    let mut sw = sevenz_rust2::ArchiveWriter::new(out).map_err(|e| anyhow::Error::new(e).context(crate::tr::tr("7z oluşturulamadı")))?;
    sw.set_content_methods(sz_content_methods_mt(level, password, true, dict));
    // folders and empty files carry no data (a link does: some file systems give its size as 0)
    for item in items.iter().filter(|i| i.is_dir || i.size == 0 && !i.is_link()) {
        if (ctx.cancelled)() {
            ctx.was_cancelled = true;
            bail!("iptal");
        }
        sw.push_archive_entry::<&[u8]>(sz_entry(item), None).map_err(|e| anyhow::Error::new(e).context("7z'ye eklenemedi"))?;
    }
    // the rest solid (like 7-Zip), in blocks; LZMA2 compresses each block on several threads
    let files: Vec<&Item> = items.iter().filter(|i| !i.is_dir && (i.size > 0 || i.is_link())).collect();
    let cell = std::cell::RefCell::new(ctx);
    let mut start = 0;
    while start < files.len() {
        let mut end = start;
        let mut bytes = 0u64;
        while end < files.len() && (end == start || bytes + files[end].size <= SOLID_BLOCK) {
            bytes += files[end].size;
            end += 1;
        }
        let block = &files[start..end];
        let entries: Vec<ArchiveEntry> = block.iter().map(|i| sz_entry(i)).collect();
        let readers: Vec<SourceReader<LazySource>> =
            block.iter().map(|i| SourceReader::new(LazySource { item: i, file: None, finished: false, ctx: &cell })).collect();
        let r = sw.push_archive_entries(entries, readers);
        if cell.borrow().was_cancelled {
            bail!("iptal");
        }
        r.map_err(|e| anyhow::Error::new(e).context("7z'ye eklenemedi"))?;
        start = end;
    }
    let finished = sw.finish();
    if cancelled() {
        cell.borrow_mut().was_cancelled = true;
        bail!("iptal");
    }
    finished?.flush()?;
    Ok(())
}

fn tar_put<W: Write>(tb: &mut tar::Builder<W>, item: &Item, ctx: &mut CompressCtx) -> Result<()> {
    if (ctx.cancelled)() {
        ctx.was_cancelled = true;
        bail!("iptal");
    }
    let failed = || crate::tr::tr("Okunamadı: {path}").replace("{path}", &item.path.display().to_string());
    let meta = fs::symlink_metadata(&item.path).with_context(failed)?;
    let mut h = tar::Header::new_gnu();
    h.set_metadata(&meta);
    if item.is_dir {
        h.set_entry_type(tar::EntryType::Directory);
        h.set_size(0);
        tb.append_data(&mut h, format!("{}/", item.name), io::empty())?;
    } else if item.is_link() {
        tb.append_link(&mut h, &item.name, fs::read_link(&item.path).with_context(failed)?)?;
        ctx.done += item.size;
    } else {
        h.set_entry_type(tar::EntryType::Regular);
        h.set_size(item.size);
        let src = feed(item, ctx)?;
        // Exactly the bytes the header says: a file that grew since the folder was read (a log being written) put its new end where
        // the next header belongs, and everything after it was lost. One that got shorter is filled up with zeros, as tar does.
        let src = BufReader::with_capacity(CHUNK, src).chain(io::repeat(0)).take(item.size);
        tb.append_data(&mut h, &item.name, src)
            .with_context(|| format!("Eklenemedi: {}", item.path.display()))?;
    }
    Ok(())
}

fn write_tar_zst(items: &[Item], part: &mut Part, level: u32, ctx: &mut CompressCtx) -> Result<()> {
    let mut tb = tar::Builder::new(zstd_encoder(BufWriter::with_capacity(CHUNK, part), level)?);
    for item in items {
        tar_put(&mut tb, item, ctx)?;
    }
    let enc = tb.into_inner()?;
    enc.finish()?.flush()?;
    Ok(())
}

fn write_tar(items: &[Item], part: &mut Part, ctx: &mut CompressCtx) -> Result<()> {
    let mut tb = tar::Builder::new(BufWriter::with_capacity(CHUNK, part));
    for item in items {
        tar_put(&mut tb, item, ctx)?;
    }
    tb.into_inner()?.flush()?;
    Ok(())
}

fn write_tar_gz(items: &[Item], part: &mut Part, level: u32, ctx: &mut CompressCtx) -> Result<()> {
    let enc = pardeflate::ParGz::new(BufWriter::with_capacity(CHUNK, part), level.min(9))?;
    let mut tb = tar::Builder::new(enc);
    for item in items {
        tar_put(&mut tb, item, ctx)?;
    }
    tb.into_inner()?.finish()?.flush()?;
    Ok(())
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    #[test]
    fn numbered_tar_downloads_keep_the_compressed_tar_format() {
        assert_eq!(kind_of_name("project.tar (1).gz"), Some(Kind::TarGz));
        assert_eq!(kind_of_name("project.tar (12).xz"), Some(Kind::TarXz));
        assert_eq!(kind_of_name("project.tar (2).zst"), Some(Kind::TarZst));
        assert_eq!(kind_of_name("project.tar (3).bz2"), Some(Kind::TarBz2));
        assert_eq!(kind_of_name("notes (1).gz"), Some(Kind::Gz));
        assert_eq!(kind_of_name("project.tar (draft).gz"), Some(Kind::Gz));
    }

    /// A private security report: a link someone put at the `.part` name is never written through, and a name that is taken when the file is
    /// made fails instead of being opened (what closes the window between the removal and the open).
    #[test]
    fn the_part_file_never_writes_through_a_link_put_at_its_name() {
        let dir = std::env::temp_dir().join(format!("rf-part-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        fs::write(&victim, b"keep me").unwrap();
        let part = dir.join("a.zip.part");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&victim, &part).is_ok();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&victim, &part).is_ok();
        // (making links needs Developer Mode on Windows: without it the first half has nothing to try)
        if linked {
            let mut f = create_part(&part).unwrap();
            std::io::Write::write_all(&mut f, b"archive").unwrap();
            drop(f);
            assert_eq!(fs::read(&victim).unwrap(), b"keep me", "the link's target is untouched");
            assert!(!fs::symlink_metadata(&part).unwrap().file_type().is_symlink(), "the part file is a file of its own");
        }
        // anything at the name when it is made: an error, never an open
        fs::write(dir.join("taken"), b"x").unwrap();
        assert!(fs::OpenOptions::new().write(true).create_new(true).open(dir.join("taken")).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    fn ent(path: &str, is_dir: bool) -> ArchiveEntry {
        ArchiveEntry { path: path.into(), size: 1, packed: 0, is_dir, modified_ms: 0, encrypted: false, is_link: false }
    }

    #[test]
    fn a_numbered_tar_download_is_extracted_to_a_folder_with_its_plain_name() {
        let into = std::env::temp_dir().join(format!("rf-numbered-tar-{}", std::process::id()));
        assert_eq!(named_dir(Path::new("Photos.TAR (1).gz"), &into), into.join("Photos"));
        assert_eq!(named_dir(Path::new("İş.tar (12).zst"), &into), into.join("İş"));
        assert_eq!(smart_extract_dir(&into.join("photos.tar (2).xz")), into.join("photos"));
        // no tar, so the number is part of the name
        assert_eq!(named_dir(Path::new("notes (1).gz"), &into), into.join("notes (1)"));
        assert_eq!(named_dir(Path::new("photos (1).tar.gz"), &into), into.join("photos (1)"));
    }

    #[test]
    fn smart_extraction_wraps_only_loose_members() {
        // everything under one folder: no wrapper
        let one = [ent("photos/", true), ent("photos/a.jpg", false), ent("photos/sub/b.jpg", false)];
        assert_eq!(single_root(&one).as_deref(), Some("photos"));
        // (no directory entry of its own, back slashes)
        assert_eq!(single_root(&[ent(r"Photos\a.jpg", false), ent(r"photos\b.jpg", false)]).as_deref(), Some("Photos"));
        // loose members, a single file, nothing
        assert_eq!(single_root(&[ent("a.txt", false), ent("b/c.txt", false)]), None);
        assert_eq!(single_root(&[ent("a.txt", false)]), None);
        assert_eq!(single_root(&[]), None);

        let dir = std::env::temp_dir().join(format!("rf-smart-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let arc = dir.join("stuff.tar.gz");
        assert_eq!(smart_dest(&arc, &dir, &one), (dir.clone(), dir.join("photos")));
        assert_eq!(smart_dest(&arc, &dir, &[ent("a.txt", false)]), (dir.clone(), dir.clone()));
        let loose = [ent("a.txt", false), ent("b.txt", false)];
        assert_eq!(smart_dest(&arc, &dir, &loose), (dir.join("stuff"), dir.join("stuff")));
        // the name is taken: a new one
        fs::create_dir_all(dir.join("stuff")).unwrap();
        assert_eq!(smart_dest(&arc, &dir, &loose).0, dir.join("stuff (2)"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A tar.gz of `members` with their names as written (set_path would drop a "./"); a name ending in `/` is a folder.
    fn tgz(path: &Path, members: &[&str]) {
        let mut tb = tar::Builder::new(flate2::write::GzEncoder::new(File::create(path).unwrap(), flate2::Compression::fast()));
        for m in members {
            let dir = m.ends_with('/');
            let data = if dir { &b""[..] } else { m.as_bytes() };
            let mut h = tar::Header::new_gnu();
            h.as_old_mut().name[..m.len()].copy_from_slice(m.as_bytes());
            h.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tb.append(&h, data).unwrap();
        }
        tb.into_inner().unwrap().finish().unwrap();
    }

    /// Every item under `d` (relative, `/`-separated) with a file's bytes; a link is listed, not followed.
    fn tree(d: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        fn walk(root: &Path, d: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
            for e in fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                let rel = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                let m = fs::symlink_metadata(&p).unwrap();
                if m.file_type().is_symlink() {
                    out.push((rel + " (link)", None));
                } else if m.is_dir() {
                    out.push((rel.clone() + "/", None));
                    walk(root, &p, out);
                } else {
                    out.push((rel, Some(fs::read(&p).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        walk(d, d, &mut out);
        out.sort();
        out
    }

    #[test]
    fn extracting_makes_each_folder_once_however_many_files_it_holds() {
        fn put(ex: &mut Extractor, rel: &str, data: &[u8]) {
            let (mut data, len) = (data, data.len() as u64);
            ex.file(Path::new(rel), rel, &mut data, len, None, None, None).unwrap();
        }
        let dest = tmp("made-folders");
        fs::create_dir_all(&dest).unwrap();
        let (mut progress, cancelled) = (|_| {}, || false);
        let mut ex = Extractor::new(&dest, 0, None, &mut progress, &cancelled);
        // a folder is asked about once; the folders above it are remembered with it
        assert!(!ex.make_dir(&dest.join("a/b"), false).unwrap(), "the first ask makes the folder");
        assert!(ex.make_dir(&dest.join("a/b"), false).unwrap(), "the second ask is answered from memory");
        assert!(ex.make_dir(&dest.join("a"), false).unwrap(), "a folder above a made one is remembered too");
        assert!(ex.make_dir(&dest, false).unwrap(), "the destination is remembered too");
        for i in 0..50 {
            put(&mut ex, &format!("a/f{i}.txt"), format!("file {i}").as_bytes());
        }
        ex.dir(Path::new("a/b/c"), "a/b/c", None, None, None).unwrap();
        put(&mut ex, "a/b/c/deep.txt", b"deep");
        put(&mut ex, "top.txt", b"top");
        assert_eq!(ex.made.len(), 4, "the destination, a, a/b and a/b/c, and nothing else: {:?}", ex.made);
        assert_eq!(fs::read(dest.join("a/f49.txt")).unwrap(), b"file 49");
        assert_eq!(fs::read(dest.join("a/b/c/deep.txt")).unwrap(), b"deep");
        assert_eq!(fs::read(dest.join("top.txt")).unwrap(), b"top");
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn a_folder_deleted_mid_extract_is_made_again_for_the_next_file() {
        fn put(ex: &mut Extractor, rel: &str, data: &[u8]) -> Result<()> {
            let (mut data, len) = (data, data.len() as u64);
            ex.file(Path::new(rel), rel, &mut data, len, None, None, None)
        }
        let dest = tmp("folder-deleted");
        fs::create_dir_all(&dest).unwrap();
        let (mut progress, cancelled) = (|_| {}, || false);
        let mut ex = Extractor::new(&dest, 0, None, &mut progress, &cancelled);
        put(&mut ex, "a/one.txt", b"one").unwrap();
        // another program deletes the folder the extraction already made: the next file makes it again,
        // the way asking before every file did
        fs::remove_dir_all(dest.join("a")).unwrap();
        put(&mut ex, "a/two.txt", b"two").unwrap();
        assert_eq!(fs::read(dest.join("a/two.txt")).unwrap(), b"two");
        assert!(!dest.join("a/one.txt").exists(), "the deleted file stays deleted");
        // a file put where the folder was: the folder error, not the file error
        fs::remove_dir_all(dest.join("a")).unwrap();
        fs::write(dest.join("a"), b"x").unwrap();
        let err = put(&mut ex, "a/three.txt", b"three").unwrap_err();
        assert!(format!("{err:#}").contains("Klasör oluşturulamadı"), "{err:#}");
        let _ = fs::remove_dir_all(&dest);
    }

    fn junction(link: &Path, target: &Path) -> bool {
        #[cfg(windows)]
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(target, link).is_ok();
        made
    }

    /// Each layout ends where a listing's decision ([`smart_dest`]) puts it, also where a folder, a file or a link takes the name.
    #[test]
    fn a_smart_tar_extraction_ends_where_its_listing_put_it() {
        let layouts: [&[&str]; 7] = [
            &["proje/", "proje/a.txt", "proje/sub/b.txt"],
            &["proje/a.txt", "proje/sub/b.txt"],
            &["a.txt", "b/c.txt"],
            &["only.txt"],
            &["e/", "only.txt"],
            &[],
            &["./", "./a.txt", "./b.txt"],
        ];
        let base = tmp("smart-tar");
        for (i, members) in layouts.iter().enumerate() {
            let arch = base.join(format!("stuff{i}.tar.gz"));
            tgz(&arch, members);
            for pass in ["empty", "taken", "link"] {
                let (old, new, outside) = (base.join(format!("{i}-{pass}-old")), base.join(format!("{i}-{pass}-new")), base.join(format!("{i}-{pass}-outside")));
                fs::create_dir_all(&outside).unwrap();
                for d in [&old, &new] {
                    fs::create_dir_all(d).unwrap();
                    if pass == "taken" {
                        fs::create_dir_all(d.join("proje")).unwrap();
                        fs::write(d.join("proje/a.txt"), b"old").unwrap();
                        fs::create_dir_all(d.join(format!("stuff{i}"))).unwrap();
                        fs::write(d.join("only.txt"), b"old").unwrap();
                    } else if pass == "link" {
                        assert!(junction(&d.join("proje"), &outside), "the link could be made");
                    }
                }
                // the reference: the listing decides, then one extraction
                let (dest, was) = smart_dest(&arch, &old, &list(&arch).unwrap());
                extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
                let (_, is) = extract_smart_with(&arch, &new, &Options::default(), &mut |_| {}, &|| false).unwrap();
                let what = format!("{members:?}, {pass}");
                assert_eq!(tree(&old), tree(&new), "{what}");
                assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "{what}: nothing went through the link");
                let (was, is) = (was.strip_prefix(&old).unwrap().to_path_buf(), is.strip_prefix(&new).unwrap().to_path_buf());
                // (the listing's answer is the link itself, not the folder the members went to)
                if pass == "link" && was == Path::new("proje") {
                    assert_eq!(is, Path::new("proje (2)"), "{what}");
                } else {
                    assert_eq!(was, is, "{what}");
                }
            }
        }
        // one folder named in two spellings (NTFS does not tell them apart)
        if cfg!(windows) {
            let case = base.join("case.tar.gz");
            tgz(&case, &["Proje/a.txt", "proje/b.txt"]);
            let into = base.join("case");
            let (_, is) = extract_smart_with(&case, &into, &Options::default(), &mut |_| {}, &|| false).unwrap();
            assert_eq!(children(&into).unwrap().len(), 1);
            assert!(is.join("a.txt").is_file() && is.join("b.txt").is_file(), "{}", is.display());
        }
        // a file holding the top folder's name: the folder takes a free one
        let into = base.join("file-in-the-way");
        fs::create_dir_all(&into).unwrap();
        fs::write(into.join("proje"), b"a file").unwrap();
        let (_, is) = extract_smart_with(&base.join("stuff0.tar.gz"), &into, &Options::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!(is, into.join("proje (2)"));
        assert_eq!(fs::read(into.join("proje (2)/sub/b.txt")).unwrap(), b"proje/sub/b.txt");
        // other formats: a zip with one folder (listed first), a single compressed file (not listed)
        let zip = base.join("z.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&zip).unwrap());
            zw.start_file("proje/a.txt", zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(b"z").unwrap();
            zw.finish().unwrap();
        }
        let gz = base.join("not.txt.gz");
        {
            let mut e = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
            e.write_all(b"gz").unwrap();
            e.finish().unwrap();
        }
        let into = base.join("others");
        assert_eq!(extract_smart_with(&zip, &into, &Options::default(), &mut |_| {}, &|| false).unwrap().1, into.join("proje"));
        assert_eq!(extract_smart_with(&gz, &into, &Options::default(), &mut |_| {}, &|| false).unwrap().1, into);
        assert_eq!(fs::read(into.join("not.txt")).unwrap(), b"gz");
        let _ = fs::remove_dir_all(&base);
    }

    /// Cancelled or failed, what was written stays in the folder named after the archive, and no work folder is left.
    #[test]
    fn a_stopped_smart_tar_extraction_keeps_what_it_wrote_and_no_work_folder() {
        let base = tmp("smart-tar-stop");
        let arch = base.join("big.tar.gz");
        // bigger than parwrite::SMALL, so each member is written in the order it is read
        let data = vec![7u8; parwrite::SMALL as usize + 1];
        {
            let mut tb = tar::Builder::new(flate2::write::GzEncoder::new(File::create(&arch).unwrap(), flate2::Compression::fast()));
            for name in ["proje/one.bin", "proje/two.bin", "proje/three.bin"] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                tb.append_data(&mut h, name, &data[..]).unwrap();
            }
            tb.into_inner().unwrap().finish().unwrap();
        }
        let work_left = |d: &Path| fs::read_dir(d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".rf-extract"));
        // cancelled as the second member begins
        let into = base.join("cancel");
        let stop = Cell::new(false);
        let err = extract_smart_with(&arch, &into, &Options::default(), &mut |p| stop.set(stop.get() || p.current.ends_with("two.bin")), &|| stop.get()).unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:#}");
        assert!(!work_left(&into));
        assert_eq!(fs::read(into.join("big/proje/one.bin")).unwrap(), data);
        assert!(!into.join("big/proje/two.bin").exists());
        // cancelled before anything was written: nothing at all
        let into = base.join("at-once");
        assert!(extract_smart_with(&arch, &into, &Options::default(), &mut |_| {}, &|| true).is_err());
        assert_eq!(fs::read_dir(&into).unwrap().count(), 0);
        // a damaged archive: its error, and no work folder either
        let bytes = fs::read(&arch).unwrap();
        let cut = base.join("cut.tar.gz");
        fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
        let into = base.join("cut");
        let err = extract_smart_with(&cut, &into, &Options::default(), &mut |_| {}, &|| false).unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_none(), "{err:#}");
        assert!(!work_left(&into));
        let _ = fs::remove_dir_all(&base);
    }

    /// Files whose names are taken are asked about once, all together, and each answer holds; in every kind of archive.
    #[test]
    fn taken_names_are_asked_about_and_the_answers_hold() {
        let base = tmp("asking");
        let src = base.join("proje");
        fs::create_dir_all(src.join("sub")).unwrap();
        for f in ["a.txt", "b.txt", "c.txt", "sub/d.txt"] {
            fs::write(src.join(f), format!("new {f}")).unwrap();
        }
        // three of the four are there
        let there = |d: &Path| {
            fs::create_dir_all(d.join("proje/sub")).unwrap();
            for f in ["a.txt", "b.txt", "sub/d.txt"] {
                fs::write(d.join("proje").join(f), "old").unwrap();
            }
        };
        let files = |d: &Path| -> Vec<String> {
            tree(d).into_iter().filter_map(|(p, data)| Some(format!("{p}={}", String::from_utf8(data?).unwrap()))).collect()
        };
        for (name, format) in [("x.zip", Format::Zip), ("x.7z", Format::SevenZ), ("x.tar.zst", Format::TarZst)] {
            let arch = base.join(name);
            compress(std::slice::from_ref(&src), &arch, format, 1, &mut |_| {}, &|| false).unwrap();
            let run = |into: &Path, place: Place, ask: Ask| extract_asking(&arch, into, place, &Options::default(), ask, &mut |_| {}, &|| false);

            let into = base.join(format!("{name}-each"));
            there(&into);
            let mut asked = Vec::new();
            let mut each = |found: &[Clash]| {
                asked.extend(found.iter().map(|c| (c.name.clone(), c.size, c.there.clone())));
                Some(found.iter().map(|c| match &*c.name {
                    "proje/a.txt" => Taken::Replace,
                    "proje/b.txt" => Taken::Skip,
                    _ => Taken::As("e.txt".into()),
                }).collect())
            };
            let (_, at) = run(&into, Place::Smart, &mut each).unwrap();
            asked.sort();
            let want = |f: &str, size| (format!("proje/{f}"), size, into.join("proje").join(f));
            assert_eq!(asked, [want("a.txt", 9), want("b.txt", 9), want("sub/d.txt", 13)], "{name}");
            assert_eq!(at, into.join("proje"), "{name}");
            let mut is = files(&into);
            is.sort();
            assert_eq!(is, ["proje/a.txt=new a.txt", "proje/b.txt=old", "proje/c.txt=new c.txt", "proje/sub/d.txt=old", "proje/sub/e.txt=new sub/d.txt"], "{name}");

            // stopped at the question: as it was
            let into = base.join(format!("{name}-stop"));
            there(&into);
            let before = tree(&into);
            let err = run(&into, Place::Folder, &mut |_| None).unwrap_err();
            assert!(err.downcast_ref::<Cancelled>().is_some(), "{name}: {err:#}");
            assert_eq!(tree(&into), before, "{name}");

            // both kept: the number the writers always gave
            run(&into, Place::Folder, &mut keep_both).unwrap();
            assert_eq!(fs::read(into.join("proje/a (2).txt")).unwrap(), b"new a.txt", "{name}");
            assert_eq!(fs::read(into.join("proje/a.txt")).unwrap(), b"old", "{name}");

            // a folder of its own: the one that is there is used only to replace or to leave out
            let into = base.join(format!("{name}-named"));
            there(&into.join("x"));
            let (_, at) = run(&into, Place::Named, &mut keep_both).unwrap();
            assert_eq!(at, into.join("x (2)"), "{name}");
            assert_eq!(fs::read(into.join("x/proje/a.txt")).unwrap(), b"old", "{name}");
            let (_, at) = run(&into, Place::Named, &mut |found| Some(vec![Taken::Replace; found.len()])).unwrap();
            assert_eq!(at, into.join("x"), "{name}");
            assert_eq!(files(&into.join("x")), files(&into.join("x (2)")), "{name}");
            assert_eq!(fs::read_dir(&into).unwrap().count(), 2, "{name}: no work folder is left");

            // behind a link nothing is asked about and nothing is written
            let (into, outside) = (base.join(format!("{name}-link")), base.join(format!("{name}-outside")));
            fs::create_dir_all(&into).unwrap();
            there(&outside);
            assert!(junction(&into.join("proje"), &outside.join("proje")), "the link could be made");
            let before = tree(&outside);
            run(&into, Place::Folder, &mut |_| panic!("{name}: asked")).unwrap();
            assert_eq!(tree(&outside), before, "{name}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// A file that is to be replaced is there until the new one is whole: a damaged archive leaves it as it was.
    #[test]
    fn a_damaged_member_does_not_replace_the_file() {
        let base = tmp("asking-damaged");
        let file = base.join("a.txt");
        let data = vec![b'n'; 200_000];
        fs::write(&file, &data).unwrap();
        let zip = base.join("z.zip");
        compress(std::slice::from_ref(&file), &zip, Format::Zip, 0, &mut |_| {}, &|| false).unwrap();
        let mut replace = |found: &[Clash]| Some(vec![Taken::Replace; found.len()]);
        let into = base.join("into");
        fs::create_dir_all(&into).unwrap();
        fs::write(into.join("a.txt"), b"old").unwrap();
        let bytes = fs::read(&zip).unwrap();
        let mut bad = bytes.clone();
        bad[100_000] ^= 1;
        fs::write(&zip, &bad).unwrap();
        assert!(extract_asking(&zip, &into, Place::Folder, &Options::default(), &mut replace, &mut |_| {}, &|| false).is_err());
        assert_eq!(fs::read(into.join("a.txt")).unwrap(), b"old");
        assert_eq!(fs::read_dir(&into).unwrap().count(), 1, "no part of the new one stays");
        // the good one does, a read-only file too
        fs::write(&zip, &bytes).unwrap();
        let mut ro = fs::metadata(into.join("a.txt")).unwrap().permissions();
        ro.set_readonly(true);
        fs::set_permissions(into.join("a.txt"), ro).unwrap();
        extract_asking(&zip, &into, Place::Folder, &Options::default(), &mut replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(into.join("a.txt")).unwrap(), data);
        let _ = fs::remove_dir_all(&base);
    }

    /// Windows refuses to rename a folder while a file in it is open: the folder is then placed item by item.
    #[test]
    fn a_folder_with_a_file_open_in_it_is_still_placed() {
        let base = tmp("place-open");
        let from = base.join("from");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("sub/f.txt"), b"f").unwrap();
        fs::write(from.join("g.txt"), b"g").unwrap();
        let open = File::open(from.join("sub/f.txt")).unwrap();
        #[cfg(windows)]
        assert!(rename_new(&from, &base.join("plain")).is_err(), "the folder itself cannot be renamed");
        let at = place_dir(&from, &base.join("to"), &mut 0).unwrap();
        drop(open);
        assert_eq!(at, base.join("to"));
        assert_eq!(fs::read(at.join("sub/f.txt")).unwrap(), b"f");
        assert_eq!(fs::read(at.join("g.txt")).unwrap(), b"g");
        assert!(!from.exists());
        let _ = fs::remove_dir_all(&base);
    }

    use super::*;

    #[test]
    fn device_names_keep_their_data() {
        assert_eq!(windows_safe("NUL"), "NUL_");
        assert_eq!(windows_safe("con.txt"), "con_.txt");
        assert_eq!(windows_safe("COM0"), "COM0_");
        assert_eq!(windows_safe("lpt0.txt"), "lpt0_.txt");
        assert_eq!(windows_safe("COM1.tar.gz"), "COM1_.tar.gz");
        assert_eq!(windows_safe("Console.txt"), "Console.txt");
        assert_eq!(windows_safe("COM10"), "COM10");
        assert_eq!(sanitize("a/AUX/b.txt").unwrap(), Some(PathBuf::from(if cfg!(windows) { "a/AUX_/b.txt" } else { "a/AUX/b.txt" })));
    }
    use std::sync::atomic::{AtomicU32, Ordering};

    static N: AtomicU32 = AtomicU32::new(0);

    /// A fresh folder for a test, under one parent of the tests' own. The trees are not removed by the tests that make them (870
    /// `rf-archive-only-*` and 1730 `rf-archive-src-*` folders had piled up in %TEMP% by 2026-12-02), so the first call of a run
    /// removes those an earlier run left: every folder there older than an hour.
    #[test]
    fn an_archive_is_converted_beside_itself_and_nothing_is_replaced_or_left() {
        let base = tmp("convert");
        let src = base.join("src");
        fs::create_dir_all(src.join("alt")).unwrap();
        fs::write(src.join("a.txt"), b"bir").unwrap();
        fs::write(src.join("alt").join("b.txt"), b"iki").unwrap();
        let zip = base.join("photos.zip");
        compress(&[src.join("a.txt"), src.join("alt")], &zip, Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        fs::write(base.join("photos.7z"), b"already here").unwrap();
        let mut last = (0, 0);
        let made = convert(&zip, Format::SevenZ, 5, &mut |p| last = (p.done_bytes, p.total_bytes), &|| false).unwrap().path;
        assert_eq!(made, base.join("photos (2).7z"), "the name that was taken is left alone");
        assert_eq!(fs::read(base.join("photos.7z")).unwrap(), b"already here");
        let mut names: Vec<String> = list(&made).unwrap().into_iter().map(|e| e.path.replace('\\', "/")).collect();
        names.sort();
        assert!(names.contains(&"a.txt".to_string()) && names.contains(&"alt/b.txt".to_string()), "{names:?}");
        assert!(last.0 >= last.1 / 2, "the progress reached the packing half: {last:?}");
        let left: Vec<_> = fs::read_dir(&base).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(".rf-convert")).collect();
        assert!(left.is_empty(), "the work folder is gone");
        // a cancel ends it with nothing new and no work folder either
        let r = convert(&zip, Format::TarZst, 3, &mut |_| {}, &|| true);
        assert!(r.is_err());
        assert!(!base.join("photos.tar.zst").exists());
        assert!(!fs::read_dir(&base).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".rf-convert")));
    }

    fn tmp(tag: &str) -> PathBuf {
        static SWEEP: std::sync::Once = std::sync::Once::new();
        let base = std::env::temp_dir().join("rf-archive-tests");
        SWEEP.call_once(|| {
            for e in fs::read_dir(&base).into_iter().flatten().flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a.as_secs() > 3600);
                if old {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        });
        let d = base.join(format!("{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// root/{a.txt, big.bin, sub/b.txt, sub/deep/c.txt, empty/}
    fn make_tree() -> PathBuf {
        let root = tmp("src").join("proje");
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("a.txt"), b"merhaba dunya").unwrap();
        fs::write(root.join("sub/b.txt"), b"ikinci").unwrap();
        fs::write(root.join("sub/deep/c.txt"), "çğüşiö unicode içerik").unwrap();
        let big: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(root.join("big.bin"), big).unwrap();
        root
    }

    fn assert_same(a: &Path, b: &Path) {
        for e in fs::read_dir(a).unwrap() {
            let e = e.unwrap();
            let other = b.join(e.file_name());
            assert!(other.exists(), "eksik: {}", other.display());
            if e.path().is_dir() {
                assert_same(&e.path(), &other);
            } else {
                assert_eq!(fs::read(e.path()).unwrap(), fs::read(&other).unwrap(), "{}", other.display());
            }
        }
    }

    #[test]
    fn extracts_only_the_selected_entries() {
        for (format, name) in [(Format::Zip, "s.zip"), (Format::SevenZ, "s.7z"), (Format::TarZst, "s.tar.zst")] {
            let root = make_tree();
            let out = tmp("only");
            let arch = out.join(name);
            compress(&[root.clone()], &arch, format, 5, &mut |_| {}, &|| false).unwrap();

            // one file (case and separators don't matter)
            let dest = out.join("tek");
            let opts = Options { only: vec![r"Proje\SUB\b.txt".into()], ..Default::default() };
            let st = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!(st.files, 1, "{name}");
            assert_eq!(fs::read(dest.join("proje/sub/b.txt")).unwrap(), b"ikinci");
            assert!(!dest.join("proje/a.txt").exists() && !dest.join("proje/big.bin").exists(), "{name}");

            // a folder brings everything under it, nothing else
            let dest = out.join("klasor");
            let opts = Options { only: vec!["proje/sub".into()], ..Default::default() };
            let st = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!(st.files, 2, "{name}");
            assert_same(&root.join("sub"), &dest.join("proje/sub"));
            assert!(!dest.join("proje/a.txt").exists() && !dest.join("proje/empty").exists(), "{name}");
        }
    }

    #[test]
    fn the_selection_matcher_keeps_its_old_answers() {
        let only = |only: Vec<&str>| Only::new(&Options { only: only.into_iter().map(str::to_owned).collect(), ..Default::default() });

        // Backslashes, edge slashes, case and duplicates all normalize to the one selection.
        let o = only(vec![r"\Proje\SUB\", "/proje/sub/", "PROJE/SUB"]);
        assert!(o.wants(Path::new("proje/sub/b.txt")));
        assert!(o.wants(Path::new(r"PROJE\sub\deep\c.txt")));
        assert!(!o.wants(Path::new("proje/submarine/b.txt")), "a shared prefix is not a folder above it");
        assert!(!o.wants(Path::new("proje/a.txt")));
        assert!(o.picked(Path::new("proje/sub")));
        assert!(!o.picked(Path::new("proje/sub/b.txt")));
        assert_eq!(o.above(Path::new("proje/sub/deep/c.txt")), 1);

        // The deepest selected folder above an entry is the one that counts for `above`.
        let o = only(vec!["a", "a/b/c", "a/b/c"]);
        assert_eq!(o.above(Path::new("a/b/c/d.txt")), 2);
        assert_eq!(o.above(Path::new("a/b/c")), 2);
        assert_eq!(o.above(Path::new("a/b/x.txt")), 0);
        assert_eq!(o.above(Path::new("elsewhere/x.txt")), 0);

        // An internal `//` in a selection is kept, not tidied into a single `/`.
        let o = only(vec!["a//b"]);
        assert!(o.wants(Path::new("a//b/c.txt")));
        assert!(!o.wants(Path::new("a/b/c.txt")));
        assert!(o.picked(Path::new("a//b")));
        assert_eq!(o.above(Path::new("a//b/c.txt")), 2);

        // No selection, or one that normalizes away to nothing, extracts everything.
        for o in [only(vec![]), only(vec!["", "/", r"\"])] {
            assert!(o.wants(Path::new("anything/at/all.txt")));
            assert_eq!(o.above(Path::new("anything/at/all.txt")), 0);
            assert!(!o.picked(Path::new("anything/at/all.txt")));
        }

        // Case-sensitive matching keeps the archive's own spelling.
        let o = Only::new(&Options { only: vec!["Proje/Sub".into()], only_case_sensitive: true, ..Default::default() });
        assert!(o.wants(Path::new("Proje/Sub/b.txt")));
        assert!(!o.wants(Path::new("proje/sub/b.txt")));

        // A non-ASCII letter that folds still folds: the Kelvin sign lowercases to `k`.
        let o = only(vec!["\u{212a}elvin.txt"]);
        assert!(o.picked(Path::new("kelvin.txt")));
        assert!(o.picked(Path::new("\u{212a}ELVIN.TXT")));

        // `Taken::Skip` wins over the selection, and over extracting everything.
        let taken = HashMap::from([(PathBuf::from("proje/sub/b.txt"), Taken::Skip)]);
        let o = Only::new(&Options { only: vec!["proje".into()], taken: taken.clone(), ..Default::default() });
        assert!(!o.wants(Path::new("proje/sub/b.txt")));
        assert!(o.wants(Path::new("proje/sub/c.txt")));
        let o = Only::new(&Options { taken, ..Default::default() });
        assert!(!o.wants(Path::new("proje/sub/b.txt")));

        // The borrowed fast path is taken only where normalization changes nothing.
        assert!(matches!(only_norm_cow("proje/sub/b.txt", false), Cow::Borrowed(_)));
        assert!(matches!(only_norm_cow("Proje/Sub/B.txt", true), Cow::Borrowed(_)));
        for s in ["Proje/Sub/b.txt", r"proje\sub\b.txt", "/proje/sub/b.txt", "proje/sub/b.txt/", "\u{212a}elvin.txt"] {
            assert!(matches!(only_norm_cow(s, false), Cow::Owned(_)), "{s}");
            assert_eq!(&*only_norm_cow(s, false), only_norm(s, false));
        }
    }

    fn roundtrip(format: Format, name: &str) {
        let root = make_tree();
        let out = tmp("out");
        let arch = out.join(name);
        let mut last = Progress::default();
        let st = compress(&[root.clone()], &arch, format, 5, &mut |p| last = p, &|| false).unwrap();
        assert_eq!(st.path, arch);
        assert_eq!(st.files, 4);
        assert!(st.dirs >= 4); // proje, sub, deep, empty
        assert!(arch.exists() && !out.join(format!("{name}.rustyfiles.part")).exists());
        assert_eq!(last.done_bytes, last.total_bytes);

        let listed = list(&arch).unwrap();
        assert!(listed.iter().any(|e| e.path.trim_end_matches('/') == "proje/sub/deep/c.txt" && !e.is_dir), "{listed:?}");
        let big = listed.iter().find(|e| e.path.ends_with("big.bin")).unwrap();
        assert_eq!(big.size, 700_000);

        let dest = smart_extract_dir(&arch);
        assert_eq!(dest.file_name().unwrap().to_string_lossy(), name.split('.').next().unwrap());
        let mut prog = Vec::new();
        let es = extract(&arch, &dest, &mut |p| prog.push(p), &|| false).unwrap();
        assert_eq!(es.files, 4);
        assert_eq!(es.renamed, 0);
        assert!(!prog.is_empty());
        assert_same(&root, &dest.join("proje"));
        assert!(dest.join("proje/empty").is_dir());

        // mtime survives (seconds precision is enough; zip is 2 s)
        let m1 = fs::metadata(root.join("a.txt")).unwrap().modified().unwrap();
        let m2 = fs::metadata(dest.join("proje/a.txt")).unwrap().modified().unwrap();
        let diff = m1.duration_since(m2).or_else(|e| Ok::<_, ()>(e.duration())).unwrap();
        assert!(diff.as_secs() <= 2, "mtime kaydı: {diff:?}");

        // Second extraction into the same dir auto-renames instead of overwriting.
        let es2 = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es2.renamed, 4);
        assert!(dest.join("proje/a (2).txt").exists());
        assert_eq!(fs::read(dest.join("proje/a (2).txt")).unwrap(), b"merhaba dunya");
        assert_eq!(smart_extract_dir(&arch).file_name().unwrap().to_string_lossy(), format!("{} (2)", name.split('.').next().unwrap()));

        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn a_name_taken_while_packing_is_left_alone() {
        let dir = tmp("late-name");
        let file = dir.join("a.txt");
        fs::write(&file, vec![7; 256 * 1024]).unwrap();
        let zip = dir.join("a.zip");
        fs::write(&zip, b"first").unwrap();
        let second = dir.join("a (2).zip");
        let claim = |path: &Path| {
            if !path.exists() {
                fs::write(path, b"taken").unwrap();
            }
        };
        let made = compress(&[file], &zip, Format::Zip, 0, &mut |_| claim(&second), &|| false).unwrap();
        assert_eq!(fs::read(&zip).unwrap(), b"first");
        assert_eq!(fs::read(&second).unwrap(), b"taken");
        assert_eq!(made.path, dir.join("a (3).zip"));

        let tar = dir.join("a (3).tar");
        let converted = convert(&made.path, Format::Tar, 0, &mut |_| claim(&tar), &|| false).unwrap().path;
        assert_eq!(fs::read(&tar).unwrap(), b"taken");
        assert_eq!(converted, dir.join("a (3) (2).tar"));
        assert_eq!(list(&converted).unwrap()[0].path, "a.txt");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn zip_roundtrip() {
        roundtrip(Format::Zip, "proje.zip");
    }

    #[test]
    fn sevenz_roundtrip() {
        roundtrip(Format::SevenZ, "proje.7z");
    }

    #[test]
    fn tar_zst_roundtrip() {
        roundtrip(Format::TarZst, "proje.tar.zst");
    }

    /// A log that is written to while its folder is packed: the files after it are still there.
    #[test]
    fn a_file_that_changes_while_a_tar_is_made_does_not_break_it() {
        let d = tmp("targrow");
        let root = d.join("logs");
        // (over a block of 512 bytes more and less: within one the padding hid it)
        let was = [b'x'; 1500];
        let shorter = [&b"xxx"[..], &[0; 1497]].concat();
        for (now, want) in [(&[b'x'; 4000][..], &was[..]), (b"xxx", &shorter)] {
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("a.txt"), b"first").unwrap();
            fs::write(root.join("b.log"), was).unwrap();
            fs::write(root.join("c.txt"), b"last").unwrap();
            // (the first report comes after the folder was read)
            let mut changed = false;
            let mut progress = |_: Progress| {
                if !std::mem::replace(&mut changed, true) {
                    fs::write(root.join("b.log"), now).unwrap();
                }
            };
            let arch = compress(&[root.clone()], &d.join("logs.tar"), Format::Tar, 5, &mut progress, &|| false).unwrap().path;
            let out = d.join("out");
            extract(&arch, &out, &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(out.join("logs/a.txt")).unwrap(), b"first");
            assert!(fs::read(out.join("logs/b.log")).unwrap() == want);
            assert_eq!(fs::read(out.join("logs/c.txt")).unwrap(), b"last");
            fs::remove_dir_all(&out).unwrap();
        }
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn tar_and_tar_gz_roundtrip() {
        roundtrip(Format::Tar, "proje.tar");
        roundtrip(Format::TarGz, "proje.tar.gz");
    }

    /// An archive cut into parts reads back like the whole one; one that fits stays one file.
    #[test]
    fn split_volumes_roundtrip() {
        for (format, name) in [(Format::Zip, "proje.zip"), (Format::SevenZ, "proje.7z")] {
            let root = make_tree();
            let out = tmp("split");
            // (the name is taken by a part of an older set: a new name is used)
            fs::write(out.join(format!("{name}.001")), b"x").unwrap();
            let opts = CompressOptions { volume_size: Some(100_000), dict_size: Some(1 << 20), ..Default::default() };
            let st = compress_with(&[root.clone()], &out.join(name), format, 0, &opts, &mut |_| {}, &|| false).unwrap();
            let first = st.path.clone();
            let fname = first.file_name().unwrap().to_string_lossy().into_owned();
            assert!(fname.starts_with("proje (2).") && fname.ends_with(".001"), "{fname}");
            let parts: Vec<_> = fs::read_dir(&out).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("proje (2).")).collect();
            assert!(parts.len() >= 7, "{} parts", parts.len());
            assert!(parts.iter().all(|e| e.metadata().unwrap().len() <= 100_000));
            assert_eq!(parts.iter().map(|e| e.metadata().unwrap().len()).sum::<u64>(), st.archive_bytes);
            let dest = out.join("back");
            let es = extract(&first, &dest, &mut |_| {}, &|| false).unwrap();
            assert_eq!(es.files, 4);
            assert_same(&root, &dest.join("proje"));

            let big = CompressOptions { volume_size: Some(1 << 30), ..Default::default() };
            let st = compress_with(&[root.clone()], &out.join("tek.zip"), Format::Zip, 5, &big, &mut |_| {}, &|| false).unwrap();
            assert_eq!(st.path, out.join("tek.zip"));
            let _ = fs::remove_dir_all(&out);
            let _ = fs::remove_dir_all(&root);
        }
    }

    /// Every format, straight into its parts. Parts of 10 KB make the 700 KB file span more parts than stay open, so the headers
    /// zip and 7z fill in at the end go into reopened parts.
    #[test]
    fn every_format_is_written_into_its_parts() {
        let root = make_tree();
        let pw = "gizli-şifre";
        let cases = [
            (Format::Zip, "a.zip", None),
            (Format::Zip, "p.zip", Some(pw)),
            (Format::SevenZ, "a.7z", None),
            (Format::SevenZ, "p.7z", Some(pw)),
            (Format::Tar, "a.tar", None),
            (Format::TarGz, "a.tar.gz", None),
            (Format::TarZst, "a.tar.zst", None),
        ];
        for (format, name, password) in cases {
            let out = tmp("parts");
            let opts = CompressOptions { password: password.map(str::to_string), volume_size: Some(10_000), ..Default::default() };
            let st = compress_with(&[root.clone()], &out.join(name), format, 0, &opts, &mut |_| {}, &|| false).unwrap();
            let parts: Vec<PathBuf> = fs::read_dir(&out).unwrap().flatten().map(|e| e.path()).collect();
            assert!(parts.iter().all(|p| p.extension().is_none_or(|e| e != "part")), "{name}: {parts:?}");
            assert!(parts.iter().all(|p| fs::metadata(p).unwrap().len() <= 10_000), "{name}");
            assert_eq!(parts.iter().map(|p| fs::metadata(p).unwrap().len()).sum::<u64>(), st.archive_bytes, "{name}");
            if st.archive_bytes > 10_000 {
                assert_eq!(st.path, out.join(format!("{name}.001")), "{name}");
                assert_eq!(parts.len() as u64, st.archive_bytes.div_ceil(10_000), "{name}");
            } else {
                assert_eq!(st.path, out.join(name), "{name}");
            }
            if format == Format::Zip && password.is_none() {
                let whole = out.join("whole").join(name);
                compress_with(&[root.clone()], &whole, format, 0, &CompressOptions::default(), &mut |_| {}, &|| false).unwrap();
                let mut joined = Vec::new();
                volume::VolumeReader::open(&volume_set(&st.path)).unwrap().read_to_end(&mut joined).unwrap();
                assert!(joined == fs::read(&whole).unwrap(), "{name}: the parts differ from the archive written whole");
            }
            let o = Options { password: password.map(|p| p.to_owned().into()), ..Default::default() };
            let dest = out.join("back");
            let es = extract_with(&st.path, &dest, &o, &mut |_| {}, &|| false).unwrap();
            assert_eq!(es.files, 4, "{name}");
            assert_same(&root, &dest.join("proje"));
            let _ = fs::remove_dir_all(&out);
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// Cancelled halfway, an archive being split leaves none of its parts behind.
    #[test]
    fn a_cancelled_split_archive_leaves_no_part() {
        let root = make_tree();
        let out = tmp("parts-cancel");
        let opts = CompressOptions { volume_size: Some(10_000), ..Default::default() };
        let parts_made = || fs::read_dir(&out).map_or(0, |d| d.count());
        let e = compress_with(&[root.clone()], &out.join("c.zip"), Format::Zip, 0, &opts, &mut |_| {}, &|| parts_made() >= 3).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some(), "{e:#}");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&out);
        let _ = fs::remove_dir_all(&root);
    }

    /// The same item compressed twice at once: both wrote into `a.zip.rustyfiles.part`, so the one that ended first gave the
    /// other's half-written archive its name, and stopping the other left it at that.
    #[test]
    fn two_archives_of_one_name_at_once_do_not_share_a_part() {
        use std::sync::mpsc::{Sender, channel};
        for volume in [None, Some(10_000u64)] {
            for stop_second in [true, false] {
                let root = make_tree();
                let out = tmp("twice");
                // a job that waits once it has begun to write; what it is sent says whether it is stopped
                let job = |begun: Sender<()>| {
                    let (go, wait) = channel::<bool>();
                    let (root, dest) = (root.clone(), out.join("a.zip"));
                    let run = std::thread::spawn(move || {
                        let told = std::cell::Cell::new(None);
                        let cancelled = || {
                            if told.get().is_none() {
                                begun.send(()).unwrap();
                                told.set(Some(wait.recv().unwrap()));
                            }
                            told.get().unwrap()
                        };
                        let opts = CompressOptions { volume_size: volume, ..Default::default() };
                        compress_with(&[root], &dest, Format::Zip, 0, &opts, &mut |_| {}, &cancelled)
                    });
                    (go, run)
                };
                let (begun, has_begun) = channel();
                let (go1, first) = job(begun.clone());
                has_begun.recv().unwrap();
                let (go2, second) = job(begun);
                has_begun.recv().unwrap();
                go1.send(false).unwrap();
                let made = first.join().unwrap().unwrap().path;
                go2.send(stop_second).unwrap();
                let second = second.join().unwrap();
                let whole = |p: &Path| list(p).is_ok_and(|l| l.iter().filter(|e| !e.is_dir).count() == 4);
                assert!(whole(&made), "{volume:?}, {stop_second}: the first is whole");
                let mut names: Vec<String> = fs::read_dir(&out).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
                names.sort();
                if stop_second {
                    assert!(second.unwrap_err().downcast_ref::<Cancelled>().is_some());
                    assert!(names.iter().all(|n| n.starts_with("a.zip") && !n.ends_with(".part")), "{names:?}");
                } else {
                    let other = second.unwrap().path;
                    assert!(other != made && whole(&other), "{volume:?}: the second is whole, under a name of its own ({other:?})");
                    assert!(!names.iter().any(|n| n.ends_with(".part")), "{names:?}");
                }
                let _ = fs::remove_dir_all(&out);
                let _ = fs::remove_dir_all(&root);
            }
        }
    }

    /// A part that a run which stopped halfway left in the folder being packed is not packed into the new archive.
    #[test]
    fn a_leftover_part_is_not_packed() {
        let root = make_tree();
        fs::write(root.join("proje.zip.001.rustyfiles.part"), b"left behind").unwrap();
        let opts = CompressOptions { volume_size: Some(10_000), ..Default::default() };
        let st = compress_with(&[root.clone()], &root.join("proje.zip"), Format::Zip, 0, &opts, &mut |_| {}, &|| false).unwrap();
        let entries = list(&st.path).unwrap();
        assert!(!entries.iter().any(|e| e.path.contains("proje.zip")), "{:?}", entries.iter().map(|e| &e.path).collect::<Vec<_>>());
        assert_eq!(entries.iter().filter(|e| !e.is_dir).count(), 4);
        let _ = fs::remove_dir_all(&root);
    }

    /// A tar's small files go through the writer pool; `Options::max_bytes` must count those too, or a crafted `.tar.gz`
    /// of many small files fills TEMP for the preview (the pool once wrote them without looking at the limit).
    #[test]
    fn a_limit_stops_small_tar_members_written_by_the_pool() {
        let out = tmp("tar-bomb");
        let arch = out.join("bomb.tar");
        {
            let mut tb = tar::Builder::new(File::create(&arch).unwrap());
            for name in ["one.bin", "two.bin"] {
                let mut h = tar::Header::new_gnu();
                h.set_size(3 << 20);
                h.set_mode(0o644);
                tb.append_data(&mut h, name, vec![0u8; (3 << 20) as usize].as_slice()).unwrap();
            }
            tb.finish().unwrap();
        }
        let dest = out.join("capped");
        let opts = Options { max_bytes: Some(4 << 20), ..Default::default() };
        let err = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{err:#}").contains("büyük"), "{err:#}");
        // a small one and then a big one, which is not written by the pool: together they are over it
        let mixed = out.join("mixed.tar");
        let mut tb = tar::Builder::new(File::create(&mixed).unwrap());
        for (name, size) in [("small.bin", 3usize << 20), ("big.bin", parwrite::SMALL as usize + 1)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(size as u64);
            h.set_mode(0o644);
            tb.append_data(&mut h, name, vec![0u8; size].as_slice()).unwrap();
        }
        tb.finish().unwrap();
        drop(tb);
        let opts = Options { max_bytes: Some(parwrite::SMALL + (1 << 20)), ..Default::default() };
        let err = extract_with(&mixed, &out.join("mixed"), &opts, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{err:#}").contains("büyük"), "{err:#}");
        let free = out.join("free");
        let st = extract_with(&arch, &free, &Options::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!((st.files, st.bytes), (2, 6 << 20));
        let _ = fs::remove_dir_all(&out);
    }

    /// A member that writes more than the extraction may (a private security report: a small archive decoding to gigabytes for the
    /// preview) stops it, and leaves no half file; the same archive extracts without a limit.
    #[test]
    fn a_limit_on_the_bytes_written_stops_the_extraction() {
        let out = tmp("bomb");
        let arch = out.join("bomb.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("big.bin", o).unwrap();
            zw.write_all(&vec![0u8; 4 << 20]).unwrap();
            zw.finish().unwrap();
        }
        let dest = out.join("capped");
        let opts = Options { max_bytes: Some(1 << 20), ..Default::default() };
        let err = extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{err:#}").contains("büyük"), "{err:#}");
        assert!(!dest.join("big.bin").exists(), "no half file");
        let free = out.join("free");
        extract_with(&arch, &free, &Options::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::metadata(free.join("big.bin")).unwrap().len(), 4 << 20);
        let _ = fs::remove_dir_all(&out);
    }

    /// Packs `files` into one solid 7z (its small members are written by the pool).
    fn solid_7z(out: &Path, files: &[(String, Vec<u8>)]) -> PathBuf {
        let src = out.join("src");
        for (name, data) in files {
            let p = src.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, data).unwrap();
            File::options().write(true).open(&p).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)).unwrap();
        }
        let top: Vec<PathBuf> = fs::read_dir(&src).unwrap().map(|e| e.unwrap().path()).collect();
        let arch = out.join("solid.7z");
        compress(&top, &arch, Format::SevenZ, 1, &mut |_| {}, &|| false).unwrap();
        assert!(rarchive::Archive::open(&arch).unwrap().is_solid());
        arch
    }

    #[test]
    fn a_solid_7z_gives_every_file_its_content_date_and_a_free_name() {
        let out = tmp("solid-all");
        let mut files: Vec<(String, Vec<u8>)> = (0..300).map(|i| (format!("d{}/f{i}.txt", i % 7), format!("file {i} ").repeat(i).into_bytes())).collect();
        files.push(("d1/big.bin".into(), (0..5_000_000u32).map(|i| (i % 253) as u8).collect()));
        let arch = solid_7z(&out, &files);
        let dest = out.join("dest");
        for old in ["d3/f10.txt", "d1/big.bin"] {
            fs::create_dir_all(dest.join(old).parent().unwrap()).unwrap();
            fs::write(dest.join(old), b"was here").unwrap();
        }
        let st = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!((st.files, st.bytes, st.renamed), (301, files.iter().map(|f| f.1.len() as u64).sum(), 2));
        for (name, data) in &files {
            let got = match name.as_str() {
                "d3/f10.txt" => dest.join("d3/f10 (2).txt"),
                "d1/big.bin" => dest.join("d1/big (2).bin"),
                n => dest.join(n),
            };
            assert!(fs::read(&got).unwrap() == *data, "{name}");
            assert_eq!(fs::metadata(&got).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_700_000_000, "{name}");
            // the created time takes the entry time too (issue 4417)
            #[cfg(windows)]
            assert_eq!(fs::metadata(&got).unwrap().created().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(), 1_700_000_000, "{name}");
        }
        assert_eq!(fs::read(dest.join("d3/f10.txt")).unwrap(), b"was here");
        assert_eq!(fs::read(dest.join("d1/big.bin")).unwrap(), b"was here");
        let _ = fs::remove_dir_all(&out);
    }

    /// Issue 4195: Cancel on a 7z of one file. The cancel is asked for after the first megabyte is read; the
    /// compression has to end soon after, as cancelled, and leave no archive.
    /// Issue 8716: PeaZip showed the folders of our 7z files as files. It goes by the Windows attributes, which only Linux and the Mac
    /// got from us.
    #[test]
    fn a_7z_says_what_is_a_folder_in_the_attributes_too() {
        let dir = std::env::temp_dir().join(format!("rf-7z-attributes-{}", std::process::id()));
        fs::create_dir_all(dir.join("in/New folder/deep")).unwrap();
        fs::write(dir.join("in/New folder/deep/a.txt"), b"a").unwrap();
        fs::write(dir.join("in/empty.txt"), b"").unwrap();
        let out = dir.join("t.7z");
        compress(&[dir.join("in")], &out, Format::SevenZ, 5, &mut |_| {}, &|| false).unwrap();
        let ar = sevenz_rust2::Archive::open(&out).unwrap();
        assert_eq!(ar.files.len(), 5);
        for e in &ar.files {
            assert!(e.has_windows_attributes, "{}", e.name);
            assert_eq!(e.windows_attributes & 0x30, if e.is_directory { 0x10 } else { 0x20 }, "{}", e.name);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_single_file_7z_stops_soon_after_a_cancel() {
        let out = tmp("7z-cancel-one");
        let src = out.join("big.bin");
        // (not all zeros: the encoder must have real work, as a picture or a video gives it)
        let mut data = vec![0u8; 64 << 20];
        let mut x: u32 = 2463534242;
        for b in data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        fs::write(&src, &data).unwrap();
        let read = std::cell::Cell::new(0u64);
        let begun = std::time::Instant::now();
        let r = compress(&[src.clone()], &out.join("big.7z"), Format::SevenZ, 5, &mut |p| read.set(p.done_bytes), &|| read.get() > 1 << 20);
        // (only the early cancel is timed: the late one below reads the whole file first, which takes long on a slow runner)
        let took = begun.elapsed();
        // and when every byte was read already: the encoder is still at work on its last chunks (the card shows 100 %)
        // (the first check after the last byte is the readers' own, at the end of the file: Cancel is pressed after it, as on the card)
        read.set(0);
        let checks_after_full = std::cell::Cell::new(0u32);
        let late_cancel = || {
            if read.get() < 64 << 20 {
                return false;
            }
            checks_after_full.set(checks_after_full.get() + 1);
            checks_after_full.get() > 1
        };
        let r2 = compress(&[src.clone()], &out.join("late.7z"), Format::SevenZ, 5, &mut |p| read.set(p.done_bytes), &late_cancel);
        let late = r2.expect_err("a cancel after the last read still ends the compression");
        assert!(late.downcast_ref::<Cancelled>().is_some(), "{late:#}");
        assert!(!out.join("late.7z").exists(), "no archive is left");
        let err = r.expect_err("a cancelled compression ends with an error");
        assert!(err.downcast_ref::<Cancelled>().is_some() || format!("{err:#}").contains("iptal"), "{err:#}");
        assert!(took < std::time::Duration::from_secs(10), "the cancel took {took:?}");
        assert!(!out.join("big.7z").exists(), "no archive is left");
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn a_limit_a_failed_write_and_a_cancel_stop_a_solid_7z() {
        let out = tmp("solid-stop");
        let arch = solid_7z(&out, &[("a/one.bin".into(), vec![0; 3 << 20]), ("b/two.bin".into(), vec![1; 3 << 20])]);
        let opts = Options { max_bytes: Some(4 << 20), ..Default::default() };
        let err = extract_with(&arch, &out.join("capped"), &opts, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{err:#}").contains("büyük"), "{err:#}");
        // a folder can't be made where a file is: the pool fails on the last member, after the decoder is done
        let blocked = out.join("blocked");
        fs::create_dir_all(&blocked).unwrap();
        fs::write(blocked.join("b"), b"a file").unwrap();
        let opts = Options { only: vec!["a/one.bin".into(), "b/two.bin".into()], ..Default::default() };
        let err = extract_with(&arch, &blocked, &opts, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{err:#}").contains("Klasör oluşturulamadı"), "{err:#}");
        let dest = out.join("cancelled");
        let err = extract(&arch, &dest, &mut |_| {}, &|| true).unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_some(), "{err:#}");
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
        let _ = fs::remove_dir_all(&out);
    }

    /// The file is created without asking first (its folder, its name): what is in the way still stays as it is.
    #[test]
    fn names_that_are_taken_get_a_number_and_missing_folders_are_made() {
        let d = tmp("taken");
        let members = [("a.txt", "new a"), ("b.txt", "new b"), ("deep/er/c.txt", "new c")];
        let arch = d.join("t.zip");
        let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
        for (name, text) in members {
            zw.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            zw.write_all(text.as_bytes()).unwrap();
        }
        zw.finish().unwrap();
        // (a solid 7z's small members are written by the pool, `parwrite`)
        let solid = solid_7z(&d, &members.map(|(n, t)| (n.to_string(), t.as_bytes().to_vec())));
        for (arch, out) in [(arch, d.join("zip")), (solid, d.join("7z"))] {
            fs::create_dir_all(out.join("a.txt")).unwrap(); // a folder holds the first name
            fs::write(out.join("b.txt"), "old b").unwrap();
            let stats = extract(&arch, &out, &mut |_| {}, &|| false).unwrap();
            assert_eq!(stats.renamed, 2);
            assert!(out.join("a.txt").is_dir());
            for (name, text) in [("a (2).txt", "new a"), ("b.txt", "old b"), ("b (2).txt", "new b"), ("deep/er/c.txt", "new c")] {
                assert_eq!(fs::read_to_string(out.join(name)).unwrap(), text, "{name}");
            }
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// A private security report: a folder of the archive whose name a link already holds in the destination is
    /// made under a free name instead; nothing is written through the link. A junction on Windows (no Developer Mode needed), a
    /// symbolic link elsewhere.
    #[test]
    fn extraction_never_writes_through_a_link_already_in_the_destination() {
        let out = tmp("link-in-dest");
        let outside = out.join("outside");
        let dest = out.join("work");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&dest).unwrap();
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dest.join("sub"))
            .arg(&outside)
            .output()
            .is_ok_and(|o| o.status.success());
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, dest.join("sub")).is_ok();
        assert!(linked, "the link could be made");
        let arch = out.join("a.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zw.add_directory("sub/", o).unwrap();
            zw.start_file("sub/x.txt", o).unwrap();
            zw.write_all(b"data").unwrap();
            zw.start_file("sub/deep/y.txt", o).unwrap();
            zw.write_all(b"data2").unwrap();
            zw.finish().unwrap();
        }
        extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "nothing was written through the link");
        assert_eq!(fs::read(dest.join("sub (2)").join("x.txt")).unwrap(), b"data");
        assert_eq!(fs::read(dest.join("sub (2)").join("deep").join("y.txt")).unwrap(), b"data2");
        // a tar.gz goes another way (its small members are written by a pool, `parwrite`)
        let tgz = out.join("a.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(File::create(&tgz).unwrap(), flate2::Compression::default());
            let mut tb = tar::Builder::new(enc);
            for (name, data) in [("sub/t.txt", &b"tar1"[..]), ("sub/deep/u.txt", &b"tar2"[..])] {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                tb.append_data(&mut h, name, data).unwrap();
            }
            tb.into_inner().unwrap().finish().unwrap();
        }
        extract(&tgz, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "nothing was written through the link (tar)");
        assert!(dest.join("sub (3)").join("t.txt").is_file() || dest.join("sub (2)").join("t.txt").is_file(), "the tar's members are inside the destination");
        // so do a solid 7z's
        let sz = solid_7z(&out, &[("sub/s.txt".into(), b"7z1".to_vec()), ("sub/deep/v.txt".into(), b"7z2".to_vec())]);
        extract(&sz, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "nothing was written through the link (7z)");
        let _ = fs::remove_dir(dest.join("sub"));
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn zip_slip_rejected() {
        let out = tmp("slip");
        let arch = out.join("kotu.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zw.start_file("iyi.txt", o).unwrap();
            zw.write_all(b"ok").unwrap();
            zw.start_file("../evil.txt", o).unwrap();
            zw.write_all(b"pwn").unwrap();
            zw.finish().unwrap();
        }
        let dest = out.join("hedef");
        let err = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap_err();
        assert!(err.to_string().contains("Güvensiz"), "{err}");
        assert!(!out.join("evil.txt").exists());
        assert!(!dest.join("iyi.txt").exists(), "doğrulama yazmadan önce yapılmalı");
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn a_zip_whose_names_begin_with_dot_slash_lists_its_items_not_a_dot_folder() {
        // what Windows' `tar -a -c -f x.zip .` writes
        let out = tmp("dotroot");
        let arch = out.join("nokta.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            zw.add_directory("./", o).unwrap();
            zw.start_file("./a.txt", o).unwrap();
            zw.write_all(b"a").unwrap();
            zw.add_directory("./sub/", o).unwrap();
            zw.start_file("./sub/b.txt", o).unwrap();
            zw.write_all(b"b").unwrap();
            zw.finish().unwrap();
        }
        let names: Vec<String> = list(&arch).unwrap().into_iter().map(|e| e.path.trim_end_matches('/').to_string()).collect();
        assert_eq!(names, ["a.txt", "sub", "sub/b.txt"]);
        // a listed name is what extraction takes
        let dest = out.join("hedef");
        let o = Options { only: vec!["sub/b.txt".into()], ..Default::default() };
        extract_with(&arch, &dest, &o, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("sub").join("b.txt")).unwrap(), b"b");
        assert!(!dest.join("a.txt").exists());
        let _ = fs::remove_dir_all(&out);
    }

    /// A zip whose members have names Windows does not allow is extracted with those characters written as `_`, as Explorer does,
    /// not stopped on (Discord #general, 2026-12-16). On other systems they stay as they are.
    #[test]
    fn a_zip_with_names_windows_does_not_allow_extracts_with_underscores() {
        let out = tmp("badnames");
        let arch = out.join("bad.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            for (name, data) in [("a:b.txt", "1"), ("what?.txt", "2"), ("dir<x>/q|r*.txt", "3"), ("ends.", "4")] {
                zw.start_file(name, o).unwrap();
                zw.write_all(data.as_bytes()).unwrap();
            }
            zw.finish().unwrap();
        }
        let dest = out.join("dest");
        extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        let name = |windows: &'static str, other: &'static str| dest.join(if cfg!(windows) { windows } else { other });
        assert_eq!(fs::read(name("a_b.txt", "a:b.txt")).unwrap(), b"1");
        assert_eq!(fs::read(name("what_.txt", "what?.txt")).unwrap(), b"2");
        assert_eq!(fs::read(name("dir_x_/q_r_.txt", "dir<x>/q|r*.txt")).unwrap(), b"3");
        assert_eq!(fs::read(name("ends_", "ends.")).unwrap(), b"4");
        let _ = fs::remove_dir_all(&out);
    }

    /// The Mac app opens, copies and previews a member under the name it is listed with.
    #[cfg(not(windows))]
    #[test]
    fn a_member_is_extracted_by_the_name_it_is_listed_with() {
        let out = tmp("listed-names");
        let root = out.join("NUL");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("what?.txt"), b"question").unwrap();
        for (format, file) in [(Format::Zip, "n.zip"), (Format::SevenZ, "n.7z"), (Format::Tar, "n.tar")] {
            let arch = out.join(file);
            compress(&[root.clone()], &arch, format, 5, &mut |_| {}, &|| false).unwrap();
            let listed = list(&arch).unwrap().into_iter().find(|e| !e.is_dir).unwrap().path;
            let dest = out.join(format!("{file}-dest"));
            let opts = Options { only: vec![listed.clone()], ..Default::default() };
            extract_with(&arch, &dest, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(dest.join(&listed)).unwrap(), b"question", "{file}");
            // the folder a smart extraction shows is the one it made
            let into = out.join(format!("{file}-smart"));
            let (_, shown) = extract_smart_with(&arch, &into, &Options::default(), &mut |_| {}, &|| false).unwrap();
            assert!(shown.join("what?.txt").is_file(), "{file}: {}", shown.display());
        }
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn characters_windows_does_not_allow_are_written_as_underscores() {
        assert_eq!(legal_chars("a<b>c:d\"e|f?g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(legal_chars("ad\u{1}\u{1f}"), "ad__");
        assert_eq!(legal_chars("son."), "son_");
        assert_eq!(legal_chars("son . "), "son___");
        assert_eq!(legal_chars("Şirket ürün.txt"), "Şirket ürün.txt", "nothing else is touched");
        if cfg!(windows) {
            assert_eq!(sanitize("dir/ya: da?/ad*.txt.").unwrap().unwrap(), PathBuf::from("dir").join("ya_ da_").join("ad_.txt_"));
            // (a device name stays handled after the characters)
            assert_eq!(sanitize("a/NUL:x").unwrap().unwrap(), PathBuf::from("a").join("NUL_x"));
            // (still refused: parts of nothing but dots and spaces)
            assert!(sanitize("a/ . /b").is_err());
        } else {
            assert_eq!(sanitize("a/ . /NUL:x?").unwrap().unwrap(), PathBuf::from("a/ . /NUL:x?"));
        }
        // (still refused: leaving the target)
        assert!(sanitize("a/../b").is_err());
        assert!(sanitize("a\0b").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn an_archive_named_with_dots_stays_in_its_folder() {
        let root = tmp("dots");
        let into = root.join("in");
        fs::create_dir_all(&into).unwrap();
        for (name, folder) in [("...zip", "Arşiv"), (".. .zip", "Arşiv"), ("a. .zip", "a"), ("photos.tar.gz", "photos"), ("comic.cbz", "comic"), ("x.part1.rar", "x"), ("x.7z.001", "x")] {
            assert_eq!(own_dir(&into.join(name), &into), into.join(folder), "{name}");
        }
        assert_eq!(single_name(Path::new("...gz")), "çıktı");
        // (a file of the same name above it: "skip what is there" used to send the rest up there)
        let arch = into.join("...zip");
        let mut z = ZipWriter::new(File::create(&arch).unwrap());
        for name in ["existing.txt", "fresh.txt"] {
            z.start_file(name, SimpleFileOptions::default()).unwrap();
            z.write_all(b"new").unwrap();
        }
        z.finish().unwrap();
        fs::write(root.join("existing.txt"), "old").unwrap();
        let mut skip = |found: &[Clash]| Some(vec![Taken::Skip; found.len()]);
        extract_asking(&arch, &into, Place::Named, &Options::default(), &mut skip, &mut |_| {}, &|| false).unwrap();
        assert!(!root.join("fresh.txt").exists(), "nothing goes above the folder");
        assert!(into.join("Arşiv").join("fresh.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn two_names_that_become_one_never_replace_each_other() {
        let out = tmp("samename");
        let arch = out.join("x.zip");
        let mut z = ZipWriter::new(File::create(&arch).unwrap());
        for (name, body) in [("x?.txt", "one"), ("x*.txt", "two")] {
            z.start_file(name, SimpleFileOptions::default()).unwrap();
            z.write_all(body.as_bytes()).unwrap();
        }
        z.finish().unwrap();
        let into = out.join("to");
        fs::create_dir_all(&into).unwrap();
        fs::write(into.join("x_.txt"), "there").unwrap();
        let mut replace = |found: &[Clash]| Some(vec![Taken::Replace; found.len()]);
        extract_asking(&arch, &into, Place::Folder, &Options::default(), &mut replace, &mut |_| {}, &|| false).unwrap();
        let mut texts: Vec<String> = fs::read_dir(&into).unwrap().map(|e| fs::read_to_string(e.unwrap().path()).unwrap()).collect();
        texts.sort();
        assert_eq!(texts, ["one", "there", "two"]);
        let _ = fs::remove_dir_all(&out);
    }

    /// "Studio Inc." beside "Studio Inc", alone in its folder, and picked itself: what is packed is what was picked. The same for a file.
    #[cfg(windows)]
    #[test]
    fn a_name_that_ends_with_a_dot_or_a_space_is_packed_and_not_the_one_beside_it() {
        // (names as they are written, whatever they end with)
        let long = |p: &Path| PathBuf::from(format!(r"\\?\{}", p.display()));
        let d = tmp("dot");
        let job = d.join("job");
        let files = [
            ("Studio Inc/a.txt", "beside"),
            ("Studio Inc./a.txt", "picked"),
            ("Studio Inc./sub /b.txt", "deeper"),
            ("alone/Only./c.txt", "alone"),
            ("alone/note.", "a file alone"),
            ("data", "beside"),
            ("data.", "the longer one"),
            ("nul", "no device"),
        ];
        for (name, text) in files {
            let to = long(&job.join(name.replace('/', r"\")));
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(to, text).unwrap();
        }
        let packed = |sources: &[PathBuf], format: Format, tag: &str, want: &[(&str, &str)]| {
            let made = compress(sources, &d.join(format!("{tag}.{}", format.extension())), format, 5, &mut |_| {}, &|| false).unwrap();
            assert_eq!(made.files as usize, want.len(), "{tag} {}", format.extension());
            let out = d.join(format!("{tag}-{}", format.extension()));
            extract(&made.path, &out, &mut |_| {}, &|| false).unwrap();
            for (name, text) in want {
                assert_eq!(fs::read_to_string(out.join(name)).unwrap(), *text, "{tag} {}: {name}", format.extension());
            }
        };
        for format in [Format::Zip, Format::SevenZ, Format::TarZst, Format::Tar, Format::TarGz] {
            packed(
                &[job.clone()],
                format,
                "all",
                &[
                    ("job/Studio Inc/a.txt", "beside"),
                    ("job/Studio Inc_/a.txt", "picked"),
                    ("job/Studio Inc_/sub_/b.txt", "deeper"),
                    ("job/alone/Only_/c.txt", "alone"),
                    ("job/alone/note_", "a file alone"),
                    ("job/data", "beside"),
                    ("job/data_", "the longer one"),
                    ("job/nul_", "no device"),
                ],
            );
            packed(&[job.join("Studio Inc.")], format, "one", &[("Studio Inc_/a.txt", "picked"), ("Studio Inc_/sub_/b.txt", "deeper")]);
        }
        // the archive itself is made in the folder that is open, not in the one beside it
        let inside = compress(&[job.join("data")], &job.join("Studio Inc.").join("x.zip"), Format::Zip, 5, &mut |_| {}, &|| false).unwrap();
        assert!(long(&job.join("Studio Inc.").join("x.zip")).is_file(), "{}", inside.path.display());
        assert!(!job.join("Studio Inc").join("x.zip").exists());
        let _ = fs::remove_dir_all(long(&d));
    }

    #[test]
    fn sanitize_cases() {
        assert!(sanitize("../x").is_err());
        assert!(sanitize("a/../../x").is_err());
        assert!(sanitize("/etc/passwd").is_err());
        assert!(sanitize("a\\..\\b").is_err());
        if cfg!(windows) {
            assert!(sanitize(".. /x").is_err());
            // (no drive prefix and no stream is written: the colon becomes an underscore, so both stay inside the target)
            assert_eq!(sanitize("C:/Windows/x").unwrap().unwrap(), PathBuf::from("C_").join("Windows").join("x"));
            assert_eq!(sanitize("file.txt:stream").unwrap().unwrap(), PathBuf::from("file.txt_stream"));
        }
        assert_eq!(sanitize("./a//b/").unwrap().unwrap(), PathBuf::from("a").join("b"));
        assert_eq!(sanitize("./").unwrap(), None);
    }

    #[test]
    fn a_name_windows_would_misread_is_written_with_an_underscore_and_every_other_name_is_kept() {
        for (name, kept) in [
            ("CON", "CON_"), ("prn.txt", "prn_.txt"), ("Aux", "Aux_"), ("NUL.tar.gz", "NUL_.tar.gz"),
            ("CONIN$", "CONIN$_"), ("conout$.txt", "conout$_.txt"), ("COM0", "COM0_"), ("lpt9.txt", "lpt9_.txt"),
            ("com¹", "com¹_"), ("LPT².txt", "LPT²_.txt"), ("COM³", "COM³_"),
            ("CON ", "CON _"), ("con .txt", "con _.txt"), ("nul..txt", "nul_..txt"),
            ("Console.txt", "Console.txt"), ("COM10", "COM10"), ("COM", "COM"), ("COMA", "COMA"),
            ("CONIN", "CONIN"), ("a.txt", "a.txt"), (".txt", ".txt"), ("", ""),
        ] {
            assert_eq!(windows_safe(name), kept, "{name}");
        }
        for (name, kept) in [
            ("a<b>c:d\"e|f?g*h", "a_b_c_d_e_f_g_h"), ("ad\u{1}\u{7f}\u{85}", "ad___"),
            ("son.", "son_"), ("son ", "son_"), ("son . ", "son___"), ("...", "___"), (" ", "_"), (".", "_"),
            ("a. b", "a. b"), ("Şirket ürün.txt", "Şirket ürün.txt"), ("", ""),
        ] {
            assert_eq!(legal_chars(name), kept, "{name}");
        }
        assert_eq!(sanitize("").unwrap(), None);
        assert_eq!(sanitize("a\\b\\c.txt").unwrap().unwrap(), PathBuf::from("a").join("b").join("c.txt"));
        assert_eq!(sanitize("a/./b//").unwrap().unwrap(), PathBuf::from("a").join("b"));
        assert!(sanitize("\\a").is_err());
        assert!(sanitize("a\\..").is_err());
        if cfg!(windows) {
            assert_eq!(sanitize("a/CON/b.txt").unwrap().unwrap(), PathBuf::from("a").join("CON_").join("b.txt"));
            assert_eq!(sanitize("a/name. /b").unwrap().unwrap(), PathBuf::from("a").join("name__").join("b"));
            assert!(sanitize("a/ . /b").is_err());
        } else {
            assert_eq!(sanitize("a/CON/b.txt").unwrap().unwrap(), PathBuf::from("a").join("CON").join("b.txt"));
            assert_eq!(sanitize("a/name. /b").unwrap().unwrap(), PathBuf::from("a").join("name. ").join("b"));
        }
    }

    #[test]
    fn cancel_cleans_up() {
        let root = make_tree();
        let out = tmp("cancel");
        let arch = out.join("x.zip");
        let err = compress(&[root.clone()], &arch, Format::Zip, 5, &mut |_| {}, &|| true).unwrap_err();
        assert!(err.downcast_ref::<Cancelled>().is_some());
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    /// A folder whose names can be listed but not looked at (mode 444) was packed as an empty folder, with no message.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_looked_at_stops_the_archive_and_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let root = make_tree();
        let out = tmp("unreadable");
        fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o444)).unwrap();
        let r = compress(&[root.clone()], &out.join("x.zip"), Format::Zip, 5, &mut |_| {}, &|| false);
        // (put back before the checks: if one fails, the folder can still be removed)
        fs::set_permissions(root.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
        let e = format!("{:#}", r.expect_err("a file left out is an error"));
        assert!(e.contains("proje/sub/b.txt"), "{e}");
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0, "no archive is left");
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    /// Every member as the zip, 7z and tar crates read it: its name, its Unix mode, and its content or what it points to.
    #[cfg(unix)]
    fn stored(arch: &Path, pw: Option<&str>) -> Vec<(String, u32, String)> {
        let mut out = Vec::new();
        match kind_of(arch).unwrap() {
            Kind::Zip => {
                let mut za = zip::ZipArchive::new(File::open(arch).unwrap()).unwrap();
                for i in 0..za.len() {
                    let mut f = za.by_index_decrypt(i, pw.unwrap_or_default().as_bytes()).unwrap();
                    let name = f.name().unwrap().to_string();
                    assert_eq!(f.encrypted(), pw.is_some() && !f.is_dir(), "{name}");
                    out.push((name, f.unix_mode().unwrap(), io::read_to_string(&mut f).unwrap()));
                }
            }
            Kind::SevenZ => {
                let mut r = sevenz_rust2::ArchiveReader::open(arch, sevenz_rust2::Password::empty()).unwrap();
                r.for_each_entries(|e, data| {
                    assert!(e.windows_attributes & 0x8000 != 0, "{} has no Unix mode", e.name);
                    out.push((e.name.clone(), e.windows_attributes >> 16, io::read_to_string(data)?));
                    Ok(true)
                })
                .unwrap();
            }
            kind => {
                let mut ar = tar::Archive::new(open_stream(kind, arch, Rc::default()).unwrap());
                for e in ar.entries().unwrap() {
                    let mut e = e.unwrap();
                    let (name, mode) = (e.path().unwrap().display().to_string(), e.header().mode().unwrap());
                    let to = e.link_name().unwrap().map(|l| l.display().to_string());
                    out.push((name, mode, to.unwrap_or_else(|| io::read_to_string(&mut e).unwrap())));
                }
            }
        }
        for m in &mut out {
            m.0 = m.0.trim_end_matches('/').to_string();
        }
        out.sort();
        out
    }

    /// Every file written into a folder changes its date: they are set at the end. A folder that was there keeps its own.
    #[cfg(not(windows))]
    #[test]
    fn extracted_folders_have_the_dates_of_the_archive() {
        let out = tmp("folder-dates");
        let day = |n: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000 + n * 86_400);
        let folders = ["p", "p/a", "p/a/b", "p/empty"];
        fs::create_dir_all(out.join("p/a/b")).unwrap();
        fs::create_dir_all(out.join("p/empty")).unwrap();
        for f in ["p/x.txt", "p/a/y.txt", "p/a/b/z.txt"] {
            fs::write(out.join(f), f).unwrap();
        }
        let date = |p: &Path| fs::metadata(p).unwrap().modified().unwrap();
        for (n, f) in folders.iter().enumerate() {
            File::open(out.join(f)).unwrap().set_modified(day(n as u64)).unwrap();
        }
        for (format, pw) in [(Format::Tar, None), (Format::Zip, None), (Format::Zip, Some("pw")), (Format::SevenZ, None), (Format::SevenZ, Some("pw"))] {
            let password = pw.map(String::from);
            let arch = out.join(format!("{}.{}", pw.unwrap_or("open"), format.extension()));
            compress_with(&[out.join("p")], &arch, format, 5, &CompressOptions { password: password.clone(), ..Default::default() }, &mut |_| {}, &|| false).unwrap();
            let opts = Options { password: password.map(Into::into), ..Default::default() };
            let to = out.join(format!("to-{}-{}", format.extension(), pw.unwrap_or("open")));
            fs::create_dir_all(to.join("p/empty")).unwrap();
            let before = date(&to.join("p/empty"));
            extract_with(&arch, &to, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!([date(&to.join("p/a")), date(&to.join("p/a/b"))], [day(1), day(2)], "{format:?} {pw:?}");
            assert_eq!(date(&to.join("p/empty")), before, "{format:?} {pw:?}");
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// Off Windows a link is packed as a link, never as what it leads to, and a script can still be run.
    #[cfg(unix)]
    #[test]
    fn links_and_unix_permissions_are_packed() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let out = tmp("pack-links");
        let root = out.join("app");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("bin/run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("bin/run.sh"), fs::Permissions::from_mode(0o750)).unwrap();
        fs::set_permissions(root.join("bin"), fs::Permissions::from_mode(0o700)).unwrap();
        symlink("..", root.join("bin/up")).unwrap();
        symlink("not here", root.join("gone")).unwrap();
        // (a link that is itself what was selected)
        symlink("app/bin/run.sh", out.join("run")).unwrap();
        let members = [
            ("app", ""),
            ("app/bin", ""),
            ("app/bin/run.sh", "#!/bin/sh\n"),
            ("app/bin/up", ".."),
            ("app/gone", "not here"),
            ("run", "app/bin/run.sh"),
        ];
        let mode = |name: &str| fs::symlink_metadata(out.join(name)).unwrap().permissions().mode();
        let want = members.map(|(name, text)| (name.to_string(), mode(name), text.to_string()));

        let sources = [root, out.join("run")];
        for (format, pw) in [(Format::Zip, None), (Format::Zip, Some("pw")), (Format::SevenZ, None), (Format::Tar, None)] {
            let password = pw.map(String::from);
            let arch = out.join(format!("{}.{}", pw.unwrap_or("open"), format.extension()));
            let co = CompressOptions { password: password.clone(), ..Default::default() };
            let mut last = Progress::default();
            compress_with(&sources, &arch, format, 5, &co, &mut |p| last = p, &|| false).unwrap();
            assert_eq!(stored(&arch, pw), want, "{format:?}, password {pw:?}");
            assert_eq!(last.done_bytes, last.total_bytes, "{format:?}, password {pw:?}");
            // and when they are added to an archive
            let opts = Options { password: password.map(Into::into), ..Default::default() };
            add(&arch, &sources, "new", &opts, &mut |_| {}, &|| false).unwrap();
            let added = stored(&arch, pw).into_iter().filter_map(|m| Some((m.0.strip_prefix("new/")?.to_string(), m.1, m.2)));
            assert_eq!(added.collect::<Vec<_>>(), want, "added, {format:?}, password {pw:?}");
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// A folder is packed in name order, folder by folder: names that differ only in letter case where both can exist, a name
    /// Windows misreads beside the one it is taken for, and links (one of them broken) where links are packed.
    #[test]
    fn a_folder_is_packed_in_name_order() {
        let out = tmp("pack-order");
        let root = out.join("pack");
        fs::create_dir_all(root.join("sub")).unwrap();
        for name in ["sub/z.txt", "b.txt", "Studio Inc", "sub/m.txt", "A.txt"] {
            fs::write(root.join(name), name).unwrap();
        }
        // (written under its exact name, trailing dot and all)
        let dotted = if cfg!(windows) { PathBuf::from(format!(r"\\?\{}", root.join("Studio Inc.").display())) } else { root.join("Studio Inc.") };
        fs::write(&dotted, "dotted").unwrap();
        let mut want = vec!["pack", "pack/A.txt", "pack/Studio Inc", "pack/Studio Inc."];
        if cfg!(not(windows)) {
            // (where letter case counts, "A.txt" and "a.txt" are two files, packed in that order)
            fs::write(root.join("a.txt"), "lower").unwrap();
            want.push("pack/a.txt");
        }
        want.push("pack/b.txt");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("b.txt", root.join("link")).unwrap();
            std::os::unix::fs::symlink("not here", root.join("gone")).unwrap();
            want.extend(["pack/gone", "pack/link"]);
        }
        want.extend(["pack/sub", "pack/sub/m.txt", "pack/sub/z.txt"]);
        let items = collect(std::slice::from_ref(&root), &[]).unwrap();
        assert_eq!(items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), want);
        let _ = fs::remove_dir_all(if cfg!(windows) { PathBuf::from(format!(r"\\?\{}", out.display())) } else { out });
    }

    #[test]
    fn gz_and_tar_gz_read() {
        let out = tmp("gz");
        // single .gz
        let gz = out.join("not.txt.gz");
        {
            let mut e = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
            e.write_all(b"gz icerik").unwrap();
            e.finish().unwrap();
        }
        let l = list(&gz).unwrap();
        assert_eq!((l[0].path.as_str(), l[0].size), ("not.txt", 9));
        let dest = out.join("d");
        extract(&gz, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("not.txt")).unwrap(), b"gz icerik");

        // tar.gz
        let tgz = out.join("p.tar.gz");
        {
            let enc = flate2::write::GzEncoder::new(File::create(&tgz).unwrap(), flate2::Compression::default());
            let mut tb = tar::Builder::new(enc);
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o644);
            tb.append_data(&mut h, "k/x.txt", &b"abc"[..]).unwrap();
            tb.into_inner().unwrap().finish().unwrap();
        }
        assert_eq!(list(&tgz).unwrap()[0].path, "k/x.txt");
        let dest = smart_extract_dir(&tgz);
        assert_eq!(dest.file_name().unwrap(), "p");
        extract(&tgz, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("k/x.txt")).unwrap(), b"abc");
        let _ = fs::remove_dir_all(&out);
    }

    /// Zeros after the end are filling, as a tape or a disk image leaves it: gzip and bzip2 pass over them.
    #[test]
    fn a_gz_or_bz2_filled_up_with_zeros_is_extracted() {
        let out = tmp("padded");
        let gz = |data: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        };
        let bz = |data: &[u8]| {
            let mut e = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
            e.write_all(data).unwrap();
            e.finish().unwrap()
        };
        for (name, one, two) in [("a.txt.gz", gz(b"one "), gz(b"two")), ("b.txt.bz2", bz(b"one "), bz(b"two"))] {
            let path = out.join(name);
            // (more zeros than are read at a time)
            let zeros = vec![0; CHUNK * 2 + 5];
            let extracted = |bytes: Vec<u8>| {
                fs::write(&path, bytes).unwrap();
                let dest = out.join(format!("{name} d"));
                let _ = fs::remove_dir_all(&dest);
                extract(&path, &dest, &mut |_| {}, &|| false)?;
                Ok::<_, anyhow::Error>(fs::read(dest.join(&name[..5])).unwrap())
            };
            assert_eq!(extracted([&one[..], &two, &zeros].concat()).unwrap(), b"one two", "{name}");
            assert_eq!(list(&path).unwrap().len(), 1, "{name}");
            // anything else there is still an error, and so is a file that was cut
            assert!(extracted([&one[..], b"what is this?"].concat()).is_err(), "{name}");
            assert!(extracted([&one[..], &two[..two.len() - 3]].concat()).is_err(), "{name}");
            assert!(extracted(Vec::new()).is_err(), "{name}");
        }
        let _ = fs::remove_dir_all(&out);
    }

    /// A date outside the system's range closed the whole app (issue 5394): the entry is shown and extracted without one. A date
    /// before 1970, which tar stores as a negative number, is a real one and is kept.
    #[test]
    fn dates_out_of_range_do_not_stop_an_archive() {
        let d = tmp("tardates");
        let tgz = d.join("a.tar.gz");
        let enc = flate2::write::GzEncoder::new(File::create(&tgz).unwrap(), flate2::Compression::default());
        let mut tb = tar::Builder::new(enc);
        for (name, secs) in [("far.txt", i64::MAX), ("long_ago.txt", i64::MIN), ("1969.txt", -86_400), ("2020.txt", 1_600_000_000)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(3);
            h.set_mode(0o644);
            // GNU tar's binary form, two's complement: twelve bytes, the first with its high bit set
            h.as_old_mut().mtime[..4].fill(if secs < 0 { 0xff } else { 0 });
            h.as_old_mut().mtime[0] |= 0x80;
            h.as_old_mut().mtime[4..].copy_from_slice(&secs.to_be_bytes());
            tb.append_data(&mut h, name, &b"abc"[..]).unwrap();
        }
        tb.into_inner().unwrap().finish().unwrap();
        let dates: Vec<i64> = list(&tgz).unwrap().iter().map(|e| e.modified_ms).collect();
        assert_eq!(dates, [0, 0, -86_400_000, 1_600_000_000_000]);
        let out = d.join("out");
        extract(&tgz, &out, &mut |_| {}, &|| false).unwrap();
        for e in list(&tgz).unwrap() {
            let f = out.join(&e.path);
            assert_eq!(fs::read(&f).unwrap(), b"abc", "{}", e.path);
            if e.modified_ms != 0 {
                assert_eq!(mtime_ms(fs::metadata(&f).unwrap().modified().unwrap()), e.modified_ms, "{}", e.path);
            }
        }

        // a 7z stores Windows file times: 64 bits, and only half of them are dates
        let mut e = sevenz_rust2::ArchiveEntry::new_file("a.txt");
        e.has_last_modified_date = true;
        e.last_modified_date = u64::MAX.into();
        assert_eq!(nt_mtime(&e), None);
        let _ = fs::remove_dir_all(&d);
    }

    /// A file with holes (`tar -S`), whose header tells where its pieces belong, and one whose size is in a record beside the header,
    /// as bsdtar and Python write files over 8 GB: both were left out or came out wrong without a word.
    #[test]
    fn a_tar_keeps_its_sparse_files_and_the_sizes_beside_a_header() {
        let d = tmp("tarsizes");
        let arch = d.join("a.tar");
        let mut tb = tar::Builder::new(File::create(&arch).unwrap());
        // 512 bytes at 0, a hole, 5 bytes at 4096
        let mut h = tar::Header::new_gnu();
        h.set_path("disk.img").unwrap();
        h.set_entry_type(tar::EntryType::GNUSparse);
        h.set_mode(0o644);
        h.set_size(517);
        let g = h.as_gnu_mut().unwrap();
        for (s, (at, len)) in g.sparse.iter_mut().zip([(0u64, 512u64), (4096, 5)]) {
            s.offset.copy_from_slice(format!("{at:011o}\0").as_bytes());
            s.numbytes.copy_from_slice(format!("{len:011o}\0").as_bytes());
        }
        g.realsize.copy_from_slice(format!("{:011o}\0", 4101).as_bytes());
        h.set_cksum();
        let mut packed = vec![b'a'; 512];
        packed.extend_from_slice(b"tail!");
        tb.append(&h, &packed[..]).unwrap();
        // the header says 0 bytes, the record before it 11
        tb.append_pax_extensions([("size", &b"11"[..])]).unwrap();
        let mut h = tar::Header::new_ustar();
        h.set_path("big.bin").unwrap();
        h.set_mode(0o644);
        h.set_size(0);
        h.set_cksum();
        tb.append(&h, &b"hello there"[..]).unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o644);
        h.set_size(4);
        tb.append_data(&mut h, "last.txt", &b"last"[..]).unwrap();
        tb.into_inner().unwrap();

        let mut disk = vec![b'a'; 512];
        disk.resize(4096, 0);
        disk.extend_from_slice(b"tail!");
        let check = |arch: &Path, out: &str| {
            let sizes: Vec<(String, u64)> = list(arch).unwrap().into_iter().map(|e| (e.path, e.size)).collect();
            assert_eq!(sizes, [("disk.img".to_string(), 4101), ("big.bin".to_string(), 11), ("last.txt".to_string(), 4)]);
            let out = d.join(out);
            extract(arch, &out, &mut |_| {}, &|| false).unwrap();
            assert!(fs::read(out.join("disk.img")).unwrap() == disk);
            assert_eq!(fs::read(out.join("big.bin")).unwrap(), b"hello there");
            assert_eq!(fs::read(out.join("last.txt")).unwrap(), b"last");
        };
        check(&arch, "as made");
        create_dir(&arch, "", "new", &Options::default(), &mut |_| {}, &|| false).unwrap();
        delete(&arch, &["new".into()], &Options::default(), &mut |_| {}, &|| false).unwrap();
        check(&arch, "changed");
        let _ = fs::remove_dir_all(&d);
    }

    /// The same file with holes as a pax tar has it, in the three ways there are: an ordinary entry with only the pieces, and the rest in
    /// the records beside it. It came out as its pieces stuck together, or as the list of them.
    #[test]
    fn a_pax_tar_keeps_its_sparse_files() {
        // 512 bytes at 0, a hole, 5 bytes at 4096, a hole up to 6000
        let mut disk = vec![b'a'; 512];
        disk.resize(4096, 0);
        disk.extend_from_slice(b"tail!");
        disk.resize(6000, 0);
        let mut pieces = vec![b'a'; 512];
        pieces.extend_from_slice(b"tail!");
        let mut listed = b"3\n0\n512\n4096\n5\n6000\n0\n".to_vec();
        listed.resize(512, 0);
        listed.extend_from_slice(&pieces);
        let versions: [(&str, &str, &[(&str, &str)], &[u8]); 3] = [
            ("0.0", "disk.img", &[("size", "6000"), ("numblocks", "3"), ("offset", "0"), ("numbytes", "512"), ("offset", "4096"), ("numbytes", "5"), ("offset", "6000"), ("numbytes", "0")], &pieces),
            ("0.1", "GNUSparseFile.1/disk.img", &[("size", "6000"), ("numblocks", "3"), ("name", "disk.img"), ("map", "0,512,4096,5,6000,0")], &pieces),
            ("1.0", "GNUSparseFile.1/disk.img", &[("major", "1"), ("minor", "0"), ("name", "disk.img"), ("realsize", "6000")], &listed),
        ];
        for (version, name, records, data) in versions {
            let d = tmp("paxholes");
            let arch = d.join("a.tar");
            let mut tb = tar::Builder::new(File::create(&arch).unwrap());
            let records: Vec<(String, &[u8])> = records.iter().map(|(k, v)| (format!("GNU.sparse.{k}"), v.as_bytes())).collect();
            tb.append_pax_extensions(records.iter().map(|(k, v)| (k.as_str(), *v))).unwrap();
            let mut h = tar::Header::new_ustar();
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            tb.append_data(&mut h, name, data).unwrap();
            let mut h = tar::Header::new_ustar();
            h.set_mode(0o644);
            h.set_size(4);
            tb.append_data(&mut h, "last.txt", &b"last"[..]).unwrap();
            tb.into_inner().unwrap();

            let check = |arch: &Path, out: &str| {
                let sizes: Vec<(String, u64)> = list(arch).unwrap().into_iter().map(|e| (e.path, e.size)).collect();
                assert_eq!(sizes, [("disk.img".to_string(), 6000), ("last.txt".to_string(), 4)], "{version} {out}");
                let out = d.join(out);
                extract(arch, &out, &mut |_| {}, &|| false).unwrap();
                assert!(fs::read(out.join("disk.img")).unwrap() == disk, "{version} {}", out.display());
                assert_eq!(fs::read(out.join("last.txt")).unwrap(), b"last");
            };
            check(&arch, "as made");
            check(&convert(&arch, Format::Zip, 1, &mut |_| {}, &|| false).unwrap().path, "converted");
            create_dir(&arch, "", "new", &Options::default(), &mut |_| {}, &|| false).unwrap();
            delete(&arch, &["new".into()], &Options::default(), &mut |_| {}, &|| false).unwrap();
            check(&arch, "changed");
            let _ = fs::remove_dir_all(&d);
        }
    }

    /// Records that do not fit the file they are beside: an error, not a wrong file.
    #[test]
    fn a_damaged_list_of_a_sparse_file_is_an_error() {
        let maps = ["0,512,4096", "0,512,100,5", "4096,5,0,512", "0,512,6000,5", "0,512,4096,6", "0,512,18446744073709551615,5", "0,512,x,5"];
        let lists = ["3\n0\n512\n4096\n5\n", "2\n0\n512\n4096\n6\n", "99999999999\n0\n512\n", "\n", "2\n0\n512\n123456789012345678901234567890\n5\n"];
        let d = tmp("paxdamaged");
        for (i, (map, list)) in maps.iter().map(|m| (Some(m), "")).chain(lists.iter().map(|l| (None, *l))).enumerate() {
            let arch = d.join(format!("{i}.tar"));
            let mut tb = tar::Builder::new(File::create(&arch).unwrap());
            let mut data = list.as_bytes().to_vec();
            data.resize(if map.is_some() { 0 } else { 512 }, 0);
            data.resize(data.len() + 517, b'a');
            match map {
                Some(map) => tb.append_pax_extensions([("GNU.sparse.size", &b"6000"[..]), ("GNU.sparse.map", map.as_bytes())]).unwrap(),
                None => tb.append_pax_extensions([("GNU.sparse.major", &b"1"[..]), ("GNU.sparse.realsize", b"6000")]).unwrap(),
            }
            let mut h = tar::Header::new_ustar();
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            tb.append_data(&mut h, "disk.img", &data[..]).unwrap();
            tb.into_inner().unwrap();
            assert!(extract(&arch, &d.join(format!("out{i}")), &mut |_| {}, &|| false).is_err(), "{i}");
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Issue 8945: a big tar was read to its end for its list, again each time it grew, and nothing could stop it.
    #[test]
    fn a_tar_is_listed_without_reading_its_members_and_can_be_stopped() {
        let d = tmp("tarskip");
        let (arch, packed) = (d.join("a.tar"), d.join("a.tar.gz"));
        let mut tb = tar::Builder::new(Vec::new());
        let mut add = |name: &str, data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            tb.append_data(&mut h, name, data).unwrap();
        };
        add("first.txt", b"1");
        add("big.bin", &vec![7; 32 << 20]);
        for i in 0..200 {
            add(&format!("small/{i}.txt"), &vec![1; i * 7]);
        }
        add(&format!("{}/long.txt", "x".repeat(150)), b"long");
        let raw = tb.into_inner().unwrap();
        fs::write(&arch, &raw).unwrap();
        let mut gz = flate2::write::GzEncoder::new(File::create(&packed).unwrap(), flate2::Compression::fast());
        gz.write_all(&raw).unwrap();
        gz.finish().unwrap();
        let reads = Cell::new(0);
        let listed = list_until(&arch, &Options::default(), &|| { reads.set(reads.get() + 1); false }).unwrap();
        let of = |l: &[ArchiveEntry]| l.iter().map(|e| (e.path.clone(), e.size)).collect::<Vec<_>>();
        assert_eq!(listed.len(), 203);
        assert_eq!(listed[1].size, 32 << 20);
        assert_eq!(of(&listed), of(&list(&packed).unwrap()), "the same list as when every byte is read");
        // (read to its end in the pieces of 32 KB the tar crate asks for, the big member alone is 1024 reads)
        assert!(reads.get() < 700, "{} reads", reads.get());
        for a in [&arch, &packed] {
            let asked = Cell::new(0);
            assert!(list_until(a, &Options::default(), &|| { asked.set(asked.get() + 1); asked.get() > 3 }).is_err());
            assert_eq!(asked.get(), 4, "nothing is read after the stop");
        }
        // cut off in the middle of a member, as it is while it is written: an error, as before
        fs::write(&arch, &raw[..20 << 20]).unwrap();
        assert!(list(&arch).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    /// `tar -cf a.tar ./a.log` stores the names with a leading "./", plus a "./" root entry: the listing must not show a "." folder.
    #[test]
    fn tar_listing_drops_dot_slash() {
        let d = tmp("tardot");
        let arch = d.join("a.tar");
        let mut tb = tar::Builder::new(File::create(&arch).unwrap());
        // the names are written into the header as they are (set_path would drop the "./")
        let mut put = |name: &str, dir: bool, data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            h.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            tb.append(&h, data).unwrap();
        };
        put("./", true, b"");
        put("./a.log", false, b"abc");
        put("./sub/b.log", false, b"de");
        tb.finish().unwrap();
        let mut paths: Vec<String> = list(&arch).unwrap().into_iter().map(|e| e.path).collect();
        paths.sort();
        assert_eq!(paths, ["a.log", "sub/b.log"]);
        let _ = fs::remove_dir_all(&d);
    }

    fn pw_opts(p: &str) -> Options {
        Options { password: Some(p.to_owned().into()), ..Default::default() }
    }

    fn is_pw(e: &anyhow::Error, want: PasswordError) -> bool {
        e.downcast_ref::<PasswordError>() == Some(&want)
    }

    fn password_roundtrip(format: Format, name: &str) {
        let root = make_tree();
        let out = tmp("pw");
        let arch = out.join(name);
        let co = CompressOptions { password: Some("gizli-şifre 1".into()), ..Default::default() };
        compress_with(&[root.clone()], &arch, format, 5, &co, &mut |_| {}, &|| false).unwrap();
        assert!(needs_password(&arch).unwrap());

        // no password / wrong password: typed errors, nothing written
        let dest = out.join("d");
        let e = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap_err();
        assert!(is_pw(&e, PasswordError::Required), "{e:?}");
        let e = extract_with(&arch, &dest, &pw_opts("yanlis"), &mut |_| {}, &|| false).unwrap_err();
        assert!(is_pw(&e, PasswordError::Wrong), "{e:?}");
        assert!(!dest.join("proje/a.txt").exists());

        // listing: zip names are public; 7z hides them behind the header encryption
        match format {
            Format::Zip => {
                let l = list(&arch).unwrap();
                assert!(l.iter().any(|e| e.path.ends_with("a.txt")));
                // members are marked encrypted (the list shows a lock); folders are not
                assert!(l.iter().filter(|e| !e.is_dir).all(|e| e.encrypted), "{l:?}");
            }
            _ => {
                let e = list(&arch).unwrap_err();
                assert!(is_pw(&e, PasswordError::Required), "{e:?}");
                let e = list_with(&arch, &pw_opts("yanlis")).unwrap_err();
                assert!(is_pw(&e, PasswordError::Wrong), "{e:?}");
            }
        }
        let l = list_with(&arch, &pw_opts("gizli-şifre 1")).unwrap();
        assert!(l.iter().any(|e| e.path.trim_end_matches('/') == "proje/sub/deep/c.txt"), "{l:?}");

        let es = extract_with(&arch, &dest, &pw_opts("gizli-şifre 1"), &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 4);
        assert_same(&root, &dest.join("proje"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn zip_password_roundtrip() {
        password_roundtrip(Format::Zip, "p.zip");
    }

    #[test]
    fn sevenz_password_roundtrip() {
        password_roundtrip(Format::SevenZ, "p.7z");
    }

    /// A 7z with only its content encrypted (7-Zip without "Encrypt file names"): the names list
    /// without a password, marked encrypted, and the probe asks for one.
    #[test]
    fn sevenz_content_only_encrypted() {
        let out = tmp("7zcontent");
        let arch = out.join("c.7z");
        let mut sw = sevenz_rust2::ArchiveWriter::create(&arch).unwrap();
        sw.set_content_methods(sz_content_methods(5, Some("gizli")));
        sw.set_encrypt_header(false);
        sw.push_archive_entry(sevenz_rust2::ArchiveEntry::new_file("a.txt"), Some(&b"merhaba"[..])).unwrap();
        sw.finish().unwrap();
        assert!(needs_password(&arch).unwrap());
        let l = list(&arch).unwrap();
        assert!(l.iter().any(|e| e.path == "a.txt" && e.encrypted), "{l:?}");
        let _ = fs::remove_dir_all(&out);
    }

    /// Issue 6662: a ZIP whose password another program turned into bytes in the user's code page opens, and a file added to it gets
    /// the same password.
    #[test]
    fn zip_password_in_the_code_page_of_the_region() {
        use zip::unstable::write::FileOptionsExt;
        // a letter outside plain English that this PC's code page has
        let Some((pw, bytes)) = ["şifre", "密码", "é1", "пароль"].iter().find_map(|p| Some((*p, names::password_bytes(p).get(1)?.clone()))) else { return };
        for aes in [true, false] {
            let out = tmp(if aes { "pwcp-aes" } else { "pwcp-old" });
            let arch = out.join("z.zip");
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            let o = if aes { o.with_aes_encryption_bytes(zip::AesMode::Aes256, &bytes) } else { o.with_deprecated_encryption(&bytes).unwrap() };
            zw.start_file("x.txt", o).unwrap();
            zw.write_all(b"icerik").unwrap();
            zw.finish().unwrap();
            check_password(&arch, &pw_opts(pw)).unwrap();
            // (the old encryption checks one byte: about one wrong password in 256 gets past it, four of them do not)
            assert!(["yanlış", "başka", "hiçbiri", "öteki"].iter().any(|w| check_password(&arch, &pw_opts(w)).is_err()));
            let new = out.join("yeni.txt");
            fs::write(&new, b"yeni").unwrap();
            edit::add(&arch, &[new], "", &pw_opts(pw), &mut |_| {}, &|| false).unwrap();
            let mut za = zip::ZipArchive::new(File::open(&arch).unwrap()).unwrap();
            for i in 0..za.len() {
                assert!(za.by_index_decrypt(i, &bytes).is_ok(), "aes {aes}: entry {i} has the archive's password");
            }
            let dest = out.join("d");
            extract_with(&arch, &dest, &pw_opts(pw), &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(dest.join("x.txt")).unwrap(), b"icerik");
            assert_eq!(fs::read(dest.join("yeni.txt")).unwrap(), b"yeni");
            let _ = fs::remove_dir_all(&out);
        }
    }

    /// The old encryption checks one byte: in one archive of 256 a wrong reading of the password passes too, and it was taken when it came
    /// first. A file added then got another password than the rest, and the archive did not extract.
    #[test]
    fn a_reading_of_the_password_that_passes_by_chance_is_not_taken() {
        use zip::unstable::write::FileOptionsExt;
        let Some((pw, page)) = ["şifre", "密码", "é1", "пароль"].iter().find_map(|p| Some((*p, names::password_bytes(p).get(1)?.clone()))) else { return };
        let utf8 = pw.as_bytes().to_vec();
        for (right, wrong) in [(&page, &utf8), (&utf8, &page)] {
            for files in [&["x.txt"][..], &["x.txt", "y.txt"]] {
                // (the salt is random: about 256 archives until the wrong reading passes for the first file)
                let archive = (0..100_000).find_map(|_| {
                    let mut zw = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
                    for name in files {
                        zw.start_file(*name, zip::write::SimpleFileOptions::default().with_deprecated_encryption(right).unwrap()).unwrap();
                        zw.write_all(b"icerik").unwrap();
                    }
                    let mut za = zw.finish_into_readable().unwrap();
                    let passes = za.by_index_decrypt(0, wrong).is_ok();
                    passes.then(|| za.into_inner().into_inner())
                });
                let out = tmp("pwchance");
                let arch = out.join("z.zip");
                fs::write(&arch, archive.unwrap()).unwrap();
                let mut za = zip::ZipArchive::new(File::open(&arch).unwrap()).unwrap();
                assert_eq!(zip_password(&mut za, &pw_opts(pw)).unwrap().as_slice(), right, "{files:?}");
                check_password(&arch, &pw_opts(pw)).unwrap();
                let new = out.join("yeni.txt");
                fs::write(&new, b"yeni").unwrap();
                edit::add(&arch, &[new], "", &pw_opts(pw), &mut |_| {}, &|| false).unwrap();
                let dest = out.join("d");
                extract_with(&arch, &dest, &pw_opts(pw), &mut |_| {}, &|| false).unwrap();
                assert_eq!(fs::read(dest.join("x.txt")).unwrap(), b"icerik");
                assert_eq!(fs::read(dest.join("yeni.txt")).unwrap(), b"yeni");
                let _ = fs::remove_dir_all(&out);
            }
        }
    }

    #[test]
    fn zip_zipcrypto_read() {
        // Legacy ZipCrypto archive (what older tools write).
        let out = tmp("zc");
        let arch = out.join("z.zip");
        {
            let mut zw = zip::ZipWriter::new(File::create(&arch).unwrap());
            use zip::unstable::write::FileOptionsExt;
            let o = zip::write::SimpleFileOptions::default().with_deprecated_encryption(b"pw").unwrap();
            zw.start_file("x.txt", o).unwrap();
            zw.write_all(b"zipcrypto icerik").unwrap();
            zw.finish().unwrap();
        }
        assert!(needs_password(&arch).unwrap());
        let e = extract(&arch, &out.join("d"), &mut |_| {}, &|| false).unwrap_err();
        assert!(is_pw(&e, PasswordError::Required));
        let e = extract_with(&arch, &out.join("d"), &pw_opts("nope"), &mut |_| {}, &|| false).unwrap_err();
        assert!(is_pw(&e, PasswordError::Wrong), "{e:?}");
        extract_with(&arch, &out.join("d"), &pw_opts("pw"), &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(out.join("d/x.txt")).unwrap(), b"zipcrypto icerik");
        let _ = fs::remove_dir_all(&out);
    }

    /// The password is checked up front (ZIP lists fine without one, so a listing can't tell).
    #[test]
    fn check_password_zip_and_7z() {
        let root = make_tree();
        for (fmt, name) in [(Format::Zip, "c.zip"), (Format::SevenZ, "c.7z")] {
            let out = tmp("chk");
            let arch = out.join(name);
            let co = CompressOptions { password: Some("doğru".into()), ..Default::default() };
            compress_with(&[root.clone()], &arch, fmt, 5, &co, &mut |_| {}, &|| false).unwrap();
            check_password(&arch, &pw_opts("doğru")).unwrap();
            let e = check_password(&arch, &pw_opts("yanlış")).unwrap_err();
            assert!(is_pw(&e, PasswordError::Wrong), "{name}: {e:?}");
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn password_unsupported_for_tar_zst_and_plain_probe() {
        let root = make_tree();
        let out = tmp("pwz");
        let co = CompressOptions { password: Some("x".into()), ..Default::default() };
        let e = compress_with(&[root.clone()], &out.join("a.tar.zst"), Format::TarZst, 5, &co, &mut |_| {}, &|| false).unwrap_err();
        assert!(e.to_string().contains("parolayı desteklemiyor"));
        assert!(!out.join("a.tar.zst").exists());
        compress(&[root.clone()], &out.join("a.7z"), Format::SevenZ, 3, &mut |_| {}, &|| false).unwrap();
        compress(&[root.clone()], &out.join("a.zip"), Format::Zip, 3, &mut |_| {}, &|| false).unwrap();
        assert!(!needs_password(&out.join("a.7z")).unwrap() && !needs_password(&out.join("a.zip")).unwrap());
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    /// Splits `file` into `n` parts `<stem>.001`, `.002`, ... in `dir`; returns the first part.
    fn split_into(file: &Path, dir: &Path, stem: &str, n: usize) -> PathBuf {
        let data = fs::read(file).unwrap();
        let chunk = data.len().div_ceil(n);
        for (i, c) in data.chunks(chunk).enumerate() {
            fs::write(dir.join(format!("{stem}.{:03}", i + 1)), c).unwrap();
        }
        dir.join(format!("{stem}.001"))
    }

    fn split_roundtrip(format: Format, name: &str, split_stem: &str, password: Option<&str>) {
        let root = make_tree();
        let out = tmp("split");
        let arch = out.join(name);
        let co = CompressOptions { password: password.map(str::to_string), ..Default::default() };
        compress_with(&[root.clone()], &arch, format, 0, &co, &mut |_| {}, &|| false).unwrap();
        let parts = out.join("parts");
        fs::create_dir_all(&parts).unwrap();
        let first = split_into(&arch, &parts, split_stem, 3);
        assert_eq!(volume_set(&first).len(), 3);
        assert_eq!(volume_set(&parts.join(format!("{split_stem}.002"))).len(), 3);
        assert!(is_supported(&first), "{first:?}");
        assert!(!is_supported(&parts.join(format!("{split_stem}.002"))));
        let opts = Options { password: password.map(|p| p.to_owned().into()), ..Default::default() };
        let l = list_with(&first, &opts).unwrap();
        assert!(l.iter().any(|e| e.path.trim_end_matches('/') == "proje/sub/b.txt"), "{l:?}");
        let dest = out.join("d");
        let es = extract_with(&first, &dest, &opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 4);
        assert_same(&root, &dest.join("proje"));
        assert_eq!(needs_password(&first).unwrap(), password.is_some());
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn split_7z_volumes() {
        split_roundtrip(Format::SevenZ, "a.7z", "a.7z", None);
    }

    #[test]
    fn split_zip_volumes() {
        split_roundtrip(Format::Zip, "a.zip", "a.zip", None);
    }

    #[test]
    fn split_name_without_inner_extension_uses_magic() {
        split_roundtrip(Format::SevenZ, "a.7z", "yedek", None);
        split_roundtrip(Format::Zip, "a.zip", "yedek", None);
    }

    #[test]
    fn split_encrypted_volumes() {
        split_roundtrip(Format::SevenZ, "a.7z", "s.7z", Some("pw 1"));
        split_roundtrip(Format::Zip, "a.zip", "s.zip", Some("pw 1"));
    }

    #[test]
    fn split_tar_zst_volumes_and_extract_dir_name() {
        let root = make_tree();
        let out = tmp("splittar");
        let arch = out.join("t.tar.zst");
        compress(&[root.clone()], &arch, Format::TarZst, 3, &mut |_| {}, &|| false).unwrap();
        let first = split_into(&arch, &out, "t.tar.zst", 2);
        assert_eq!(smart_extract_dir(&first).file_name().unwrap().to_string_lossy(), "t");
        let dest = out.join("d");
        assert_eq!(extract(&first, &dest, &mut |_| {}, &|| false).unwrap().files, 4);
        assert_same(&root, &dest.join("proje"));
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn volume_reader_seek_and_read() {
        let out = tmp("vr");
        fs::write(out.join("x.001"), b"0123").unwrap();
        fs::write(out.join("x.002"), b"").unwrap();
        fs::write(out.join("x.003"), b"456789").unwrap();
        let set = volume_set(&out.join("x.001"));
        assert_eq!(set.len(), 3);
        let mut r = volume::VolumeReader::open(&set).unwrap();
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert_eq!(all, b"0123456789");
        r.seek(SeekFrom::Start(3)).unwrap();
        let mut b = [0u8; 3];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"345");
        assert_eq!(r.seek(SeekFrom::End(-2)).unwrap(), 8);
        let mut t = Vec::new();
        r.read_to_end(&mut t).unwrap();
        assert_eq!(t, b"89");
        let _ = fs::remove_dir_all(&out);
    }

    // RAR fixtures are generated by the tiny RAR 5 "store" writer in rar::fixture (no UnRAR
    // binary / network needed). Encrypted RAR cannot be generated here, so password handling
    // for RAR is covered only by the error mapping, not by a round trip.
    #[test]
    fn rar_list_extract_single_volume() {
        use rar::fixture::{Item, volume};
        let out = tmp("rar");
        let arch = out.join("proje.rar");
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(
            &arch,
            volume(
                &[
                    Item::Dir("proje"),
                    Item::File("proje/a.txt", b"merhaba rar"),
                    Item::Dir("proje/sub"),
                    Item::File("proje/sub/b\u{15f}.bin", &big),
                ],
                0,
                false,
            ),
        )
        .unwrap();
        assert!(is_supported(&arch));
        assert!(!needs_password(&arch).unwrap());
        let l = list(&arch).unwrap();
        assert_eq!(l.len(), 4, "{l:?}");
        assert!(l.iter().any(|e| e.path == "proje" && e.is_dir));
        let b = l.iter().find(|e| e.path == "proje/sub/b\u{15f}.bin").unwrap();
        assert_eq!((b.size, b.is_dir), (300_000, false));

        let dest = smart_extract_dir(&arch);
        assert_eq!(dest.file_name().unwrap(), "proje");
        let es = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 2);
        assert_eq!(fs::read(dest.join("proje/a.txt")).unwrap(), b"merhaba rar");
        assert_eq!(fs::read(dest.join("proje/sub/b\u{15f}.bin")).unwrap(), big);
        // never overwrite
        let es = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.renamed, 2);
        assert!(dest.join("proje/a (2).txt").exists());
        // cancellation leaves no temp / partial files
        let c = extract(&arch, &out.join("c"), &mut |_| {}, &|| true).unwrap_err();
        assert!(c.downcast_ref::<Cancelled>().is_some(), "{c:?}");
        let _ = fs::remove_dir_all(&out);
    }

    /// Real WinRAR archives (CC0 corpus in rarchive's tests) through our own decoder: contents,
    /// times, and the solid / compressed paths.
    #[test]
    fn rar_winrar_archives_via_rarchive() {
        // third-party (CC0) archives: not in the repository, see rarchive's tests/data/winrar
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/winrar");
        if !corpus.join("testfile.rar5.rar").exists() {
            eprintln!("skipped: tests/data/winrar is not in the repository");
            return;
        }
        // RAR 5 and RAR 3.x (WinRAR's own), plain, solid, with recovery record, locked
        for name in [
            "testfile.rar5.rar",
            "testfile.rar5.solid.cbr",
            "testfile.rar5.rr.cbr",
            "testfile.rar3.solid.rar",
            "testfile.rar3.rr.rar",
            "testfile.rar3.locked.rar",
            "testfile.rar3.av.rar",
        ] {
            let out = tmp("rarw");
            let es = extract(&corpus.join(name), &out, &mut |_| {}, &|| false).unwrap();
            assert!(es.files >= 1, "{name}");
            for e in list(&corpus.join(name)).unwrap() {
                let got = fs::read(out.join(&e.path)).unwrap();
                assert_eq!(got, fs::read(corpus.join(&e.path)).unwrap(), "{name}: {}", e.path);
                assert!(e.modified_ms > 946_684_800_000, "{name}: {} has no time", e.path);
                // the stored time lands on the file
                let mt = fs::metadata(out.join(&e.path)).unwrap().modified().unwrap();
                assert_eq!(mtime_ms(mt) / 1000, e.modified_ms / 1000, "{name}: {}", e.path);
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    /// Encrypted RAR 4 through rarchive: there is no check value, yet a wrong password is still
    /// refused up front (a small member is decoded to tell) and nothing gets written.
    #[test]
    fn rar4_encrypted_via_rarchive() {
        // made by the rars crate, checked with UnRAR (rarchive's tests/data/rar4/enc.rar)
        let arch = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/rar4-enc.rar");
        let pw = pw_opts;
        assert!(needs_password(&arch).unwrap());
        let e = check_password(&arch, &pw("yanlış")).unwrap_err();
        assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Wrong), "{e:?}");
        let out = tmp("rar4enc");
        let e = extract_with(&arch, &out, &pw("yanlış"), &mut |_| {}, &|| false).unwrap_err();
        assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Wrong), "{e:?}");
        assert!(fs::read_dir(&out).map_or(true, |mut d| d.next().is_none()), "nothing written");
        check_password(&arch, &pw("parola ✓ 123")).unwrap();
        let es = extract_with(&arch, &out, &pw("parola ✓ 123"), &mut |_| {}, &|| false).unwrap();
        assert!(es.files >= 1);
        let _ = fs::remove_dir_all(&out);
    }

    /// Encrypted RAR 5 through rarchive: password asked, checked up front, contents right.
    #[test]
    fn rar_encrypted_via_rarchive() {
        let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/generated");
        let pw = pw_opts;
        for name in ["enc-files.rar", "enc-solid-headers.rar"] {
            let arch = corpus.join(name);
            assert!(needs_password(&arch).unwrap(), "{name}");
            let out = tmp("rarenc");
            let e = extract_with(&arch, &out, &Options::default(), &mut |_| {}, &|| false).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Required), "{name}: {e:?}");
            let e = check_password(&arch, &pw("yanlış")).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Wrong), "{name}: {e:?}");
            let e = extract_with(&arch, &out, &pw("yanlış"), &mut |_| {}, &|| false).unwrap_err();
            assert_eq!(e.downcast_ref::<PasswordError>(), Some(&PasswordError::Wrong), "{name}: {e:?}");
            assert!(fs::read_dir(&out).map_or(true, |mut d| d.next().is_none()), "{name}: wrote files with a wrong password");
            check_password(&arch, &pw("şifre 123")).unwrap();
            let es = extract_with(&arch, &out, &pw("şifre 123"), &mut |_| {}, &|| false).unwrap();
            assert_eq!(es.files, 3, "{name}");
            for f in ["a.txt", "klasör/b.bin", "klasör/boş.txt"] {
                assert_eq!(fs::read(out.join(f)).unwrap(), fs::read(corpus.join("src").join(f)).unwrap(), "{name}: {f}");
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    /// Files with the same content, stored once by WinRAR, all come out, also when only a copy is asked for (issue 5153).
    #[test]
    fn rar_identical_files_stored_once() {
        use rar::fixture::{Item, volume};
        let out = tmp("rar-copies");
        let arch = out.join("same.rar");
        let copies = [
            Item::File("d/first.txt", b"same text"),
            Item::Copy("d/second.txt", "d/first.txt", 9),
            Item::Copy("third.txt", "d/second.txt", 9),
            Item::File("other.txt", b"other"),
            // a name that is no member before it: not looked for on the disk
            Item::Copy("outside.txt", "C:/Windows/win.ini", 9),
        ];
        fs::write(&arch, volume(&copies, 0, false)).unwrap();
        let all = out.join("all");
        let mut last = (0, 0);
        let es = extract(&arch, &all, &mut |p| last = (p.done_bytes, p.total_bytes), &|| false).unwrap();
        assert_eq!((es.files, es.bytes, last), (4, 32, (32, 32)));
        for (name, text) in [("d/first.txt", "same text"), ("d/second.txt", "same text"), ("third.txt", "same text"), ("other.txt", "other")] {
            assert_eq!(fs::read_to_string(all.join(name)).unwrap(), text, "{name}");
        }
        assert!(!all.join("outside.txt").exists());

        // only copies: the member with the content is not written under its own name
        let some = out.join("some");
        let opts = Options { only: vec!["d/second.txt".into(), "third.txt".into()], ..Default::default() };
        let es = extract_with(&arch, &some, &opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 2);
        assert_eq!(fs::read(some.join("d/second.txt")).unwrap(), b"same text");
        assert_eq!(fs::read(some.join("third.txt")).unwrap(), b"same text");
        assert!(!some.join("d/first.txt").exists());

        // again over the first: nothing is overwritten
        let es = extract(&arch, &all, &mut |_| {}, &|| false).unwrap();
        assert_eq!((es.files, es.renamed), (4, 4));
        assert_eq!(fs::read(all.join("third (2).txt")).unwrap(), b"same text");
        let _ = fs::remove_dir_all(&out);
    }

    /// Members split across volumes (and an encrypted set) through rarchive, from a middle volume.
    #[test]
    fn rar_split_volumes_via_rarchive() {
        let vols = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/volumes");
        for (open, pw) in [("vol.part2.rar", None), ("vol-solid.r00", None), ("vol-enc.part3.rar", Some("parça şifresi"))] {
            let out = tmp("rarvol");
            let opts = Options { password: pw.map(|p| p.to_owned().into()), ..Default::default() };
            let es = extract_with(&vols.join(open), &out, &opts, &mut |_| {}, &|| false).unwrap();
            assert_eq!(es.files, 3, "{open}");
            for f in ["gürültü.bin", "metin.txt", "küçük.txt"] {
                assert_eq!(fs::read(out.join(f)).unwrap(), fs::read(vols.join("src").join(f)).unwrap(), "{open}: {f}");
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn rar_multi_volume_part_naming() {
        use rar::fixture::{Item, volume};
        let out = tmp("rarmv");
        fs::write(out.join("m.part1.rar"), volume(&[Item::File("bir.txt", b"1")], 0, true)).unwrap();
        fs::write(out.join("m.part2.rar"), volume(&[Item::File("iki.txt", b"22")], 1, false)).unwrap();
        for open in ["m.part1.rar", "m.part2.rar"] {
            let p = out.join(open);
            assert!(is_supported(&p));
            let names: Vec<String> = list(&p).unwrap().into_iter().map(|e| e.path).collect();
            assert_eq!(names, ["bir.txt", "iki.txt"], "{open}");
        }
        assert_eq!(volume_set(&out.join("m.part2.rar")).len(), 2);
        assert_eq!(smart_extract_dir(&out.join("m.part1.rar")).file_name().unwrap(), "m");
        let dest = out.join("d");
        assert_eq!(extract(&out.join("m.part2.rar"), &dest, &mut |_| {}, &|| false).unwrap().files, 2);
        assert_eq!(fs::read(dest.join("iki.txt")).unwrap(), b"22");
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn rar_old_style_volume_names() {
        use rar::fixture::{Item, volume};
        let out = tmp("rarold");
        fs::write(out.join("o.rar"), volume(&[Item::File("a.txt", b"a")], 0, true)).unwrap();
        fs::write(out.join("o.r00"), volume(&[Item::File("b.txt", b"b")], 1, false)).unwrap();
        assert_eq!(volume_set(&out.join("o.r00")).len(), 2);
        assert_eq!(volume_set(&out.join("o.rar")).len(), 2);
        assert!(is_supported(&out.join("o.r00")));
        let names: Vec<String> = list(&out.join("o.r00")).unwrap().into_iter().map(|e| e.path).collect();
        assert_eq!(names, ["a.txt", "b.txt"]);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn rar_garbage_is_an_error_not_a_panic() {
        let out = tmp("rarbad");
        fs::write(out.join("kotu.rar"), b"bu bir rar degil").unwrap();
        assert!(list(&out.join("kotu.rar")).is_err());
        let e = extract(&out.join("kotu.rar"), &out.join("d"), &mut |_| {}, &|| false).unwrap_err();
        assert!(e.to_string().contains("arşiv değil"), "{e}");
        let _ = fs::remove_dir_all(&out);
    }

    /// What can't be opened says why, in the user's words, and writes nothing.
    #[test]
    fn rar_refusals_explain_themselves() {
        let out = tmp("rarwhy");
        // a set with its last part missing
        let vols = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/volumes");
        for f in ["vol.part1.rar", "vol.part2.rar"] {
            fs::copy(vols.join(f), out.join(f)).unwrap();
        }
        let dest = out.join("d");
        let e = extract(&out.join("vol.part1.rar"), &dest, &mut |_| {}, &|| false).unwrap_err();
        assert!(e.to_string().contains("parçası eksik"), "{e}");
        assert!(!dest.exists() || fs::read_dir(&dest).unwrap().next().is_none(), "nothing written");
        // the names still list
        assert!(!list(&out.join("vol.part1.rar")).unwrap().is_empty());

        // RAR 1.3 / 1.4 (signature "RE~^")
        let mut old = b"RE~^".to_vec();
        old.extend_from_slice(&[0u8; 64]);
        fs::write(out.join("eski.rar"), &old).unwrap();
        let e = extract(&out.join("eski.rar"), &out.join("d2"), &mut |_| {}, &|| false).unwrap_err();
        assert!(e.to_string().contains("RAR 1.3/1.4"), "{e}");
        let _ = fs::remove_dir_all(&out);
    }

    /// Builds a tiny ISO with hadris-iso's writer (dev-dependency only).
    fn make_iso(path: &Path, joliet: bool, rock_ridge: bool) -> Vec<u8> {
        use hadris_fs::{Content, Node, Tree};
        use hadris_iso::{IsoId, IsoOptions};
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 253) as u8).collect();
        let mut tree = Tree::new();
        tree.insert("readme.txt", Node::file(Content::bytes("merhaba iso"))).unwrap();
        tree.insert("docs/big.bin", Node::file(Content::bytes(big.clone()))).unwrap();
        tree.insert("docs/T\u{fc}rk\u{e7}e uzun dosya ad\u{131}.txt", Node::file(Content::bytes("uzun ad"))).unwrap();
        tree.insert("bos", Node::dir()).unwrap();
        tree.insert("a/b/c/derin.txt", Node::file(Content::bytes("derin"))).unwrap();
        let mut o = IsoOptions::default().with_id(IsoId::Volume, "TEST");
        if joliet {
            o = o.with_joliet();
        }
        if rock_ridge {
            o = o.with_rock_ridge();
        }
        let file = fs::File::options().read(true).write(true).create(true).truncate(true).open(path).unwrap();
        hadris_iso::sync::write(hadris_storage::host::FileDevice::new(file).unwrap(), &tree, &o).unwrap();
        big
    }

    fn check_iso(first: &Path, big: &[u8], long_names: bool) {
        let l = list(first).unwrap();
        let find = |n: &str| l.iter().find(|e| e.path.eq_ignore_ascii_case(n));
        assert!(find("docs").is_some_and(|e| e.is_dir), "{l:?}");
        assert!(find("bos").is_some_and(|e| e.is_dir), "{l:?}");
        assert_eq!(find("docs/big.bin").map(|e| (e.size, e.is_dir)), Some((100_000, false)), "{l:?}");
        assert!(find("a/b/c/derin.txt").is_some(), "{l:?}");
        let long = "docs/T\u{fc}rk\u{e7}e uzun dosya ad\u{131}.txt";
        assert_eq!(find(long).is_some(), long_names, "{l:?}");
        assert!(l.iter().all(|e| !e.path.contains(';')), "{l:?}");

        let out = first.parent().unwrap().join("cikti");
        let es = extract(first, &out, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, if long_names { 4 } else { 3 + 1 });
        let docs = fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_lowercase()).collect::<Vec<_>>();
        assert!(docs.contains(&"docs".to_string()), "{docs:?}");
        let docs_dir = fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy().eq_ignore_ascii_case("docs")).unwrap();
        let bigf = fs::read_dir(&docs_dir).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy().eq_ignore_ascii_case("big.bin")).unwrap();
        assert_eq!(fs::read(bigf).unwrap(), big);
        // never overwrite
        let es2 = extract(first, &out, &mut |_| {}, &|| false).unwrap();
        assert_eq!(es2.renamed, es.files);
    }

    #[test]
    fn iso_joliet_and_rock_ridge_and_primary() {
        for (joliet, rr, long) in [(true, false, true), (true, true, true), (false, false, false)] {
            let out = tmp("iso");
            let iso = out.join("disk.iso");
            let big = make_iso(&iso, joliet, rr);
            assert!(is_supported(&iso));
            check_iso(&iso, &big, long);
            if joliet && !rr {
                // exact long Unicode name survives
                let l = list(&iso).unwrap();
                assert!(l.iter().any(|e| e.path == "docs/T\u{fc}rk\u{e7}e uzun dosya ad\u{131}.txt"), "{l:?}");
            }
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn iso_split_volumes() {
        let out = tmp("isosplit");
        let iso = out.join("disk.iso");
        let big = make_iso(&iso, true, false);
        let parts = out.join("p");
        fs::create_dir_all(&parts).unwrap();
        let first = split_into(&iso, &parts, "disk.iso", 3);
        check_iso(&first, &big, true);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn udf_only_image_in_iso_file() {
        use hadris_fs::{Content, Node, Tree};
        use hadris_udf::{UdfId, UdfOptions};
        let out = tmp("udf");
        let mut tree = Tree::new();
        tree.insert("Windows Kurulum/sources/install.wim", Node::file(Content::bytes(vec![9u8; 50_000]))).unwrap();
        tree.insert("T\u{fc}rk\u{e7}e.txt", Node::file(Content::bytes("udf"))).unwrap();
        let o = UdfOptions::default().with_id(UdfId::Volume, "UDFTEST");
        let file = fs::File::options().read(true).write(true).create(true).truncate(true).open(out.join("w.iso")).unwrap();
        hadris_udf::sync::write(hadris_storage::host::FileDevice::new(file).unwrap(), &tree, &o).unwrap();
        let l = list(&out.join("w.iso")).unwrap();
        assert!(l.iter().any(|e| e.path == "Windows Kurulum/sources/install.wim" && e.size == 50_000), "{l:?}");
        assert!(l.iter().any(|e| e.path == "T\u{fc}rk\u{e7}e.txt"), "{l:?}");
        let es = extract(&out.join("w.iso"), &out.join("d"), &mut |_| {}, &|| false).unwrap();
        assert_eq!(es.files, 2);
        assert_eq!(fs::read(out.join("d/Windows Kurulum/sources/install.wim")).unwrap(), vec![9u8; 50_000]);
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn iso_garbage_is_an_error() {
        let out = tmp("isobad");
        fs::write(out.join("x.iso"), vec![7u8; 100_000]).unwrap();
        assert!(list(&out.join("x.iso")).is_err());
        let _ = fs::remove_dir_all(&out);
    }

    // ------------------------------------------------------------ editing

    fn make_tar_variant(path: &Path, kind: &str, root: &Path) {
        let items = collect(&[root.to_path_buf()], &[]).unwrap();
        let mut sink = |_: Progress| {};
        let mut ctx = CompressCtx {
            progress: &mut sink,
            cancelled: &|| false,
            done: 0,
            total: 0,
            last_emit: 0,
            was_cancelled: false,
            current: String::new(),
        };
        let f = BufWriter::new(File::create(path).unwrap());
        macro_rules! fill {
            ($w:expr) => {{
                let mut tb = tar::Builder::new($w);
                for i in &items {
                    tar_put(&mut tb, i, &mut ctx).unwrap();
                }
                tb.into_inner().unwrap()
            }};
        }
        match kind {
            "tar" => fill!(f).flush().unwrap(),
            "tar.gz" => {
                fill!(flate2::write::GzEncoder::new(f, flate2::Compression::new(3))).finish().unwrap().flush().unwrap()
            }
            "tar.xz" => {
                fill!(lzma_rust2::XzWriter::new(f, lzma_rust2::XzOptions::with_preset(1)).unwrap())
                    .finish()
                    .unwrap()
                    .flush()
                    .unwrap()
            }
            _ => unreachable!(),
        }
    }

    fn paths_of(arch: &Path, opts: &Options) -> Vec<String> {
        let mut v: Vec<String> =
            list_with(arch, opts).unwrap().into_iter().map(|e| e.path.trim_end_matches('/').to_string()).collect();
        v.sort();
        v
    }

    /// Creates an archive from the sample tree (plus an empty file), then exercises add / delete.
    fn edit_roundtrip(name: &str, make: &dyn Fn(&Path, &Path), opts: &Options) {
        let root = make_tree();
        fs::write(root.join("sifir.txt"), b"").unwrap();
        let out = tmp("edit");
        let arch = out.join(name);
        make(&arch, &root);
        assert!(is_editable(&arch), "{name}");
        let before = paths_of(&arch, opts);

        // sources: folder "ek" (x.txt, a.txt), file "b.txt" (collides with proje/sub/b.txt)
        let src = tmp("editsrc");
        fs::create_dir_all(src.join("ek")).unwrap();
        fs::write(src.join("ek/x.txt"), "yeni x").unwrap();
        fs::write(src.join("ek/a.txt"), "yeni a").unwrap();
        fs::write(src.join("b.txt"), "yeni b").unwrap();

        // 1. add into a sub folder; collision gets "(2)"
        let st = add(&arch, &[src.join("ek"), src.join("b.txt")], "proje/sub", opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!((st.added_files, st.added_dirs, st.renamed), (3, 1, 1), "{st:?}");
        let after = paths_of(&arch, opts);
        for want in ["proje/sub/ek", "proje/sub/ek/x.txt", "proje/sub/ek/a.txt", "proje/sub/b (2).txt", "proje/sub/b.txt", "proje/a.txt", "proje/sifir.txt"] {
            assert!(after.iter().any(|p| p == want), "{name}: {want} yok: {after:?}");
        }
        assert_eq!(after.len(), before.len() + 4, "{name}");
        assert!(!out.join(format!("{name}.rustyfiles.part")).exists());

        // 2. adding the same folder again renames the folder, not the files
        let st = add(&arch, &[src.join("ek")], "proje/sub", opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.renamed, 1);
        assert!(paths_of(&arch, opts).iter().any(|p| p == "proje/sub/ek (2)/x.txt"));

        // 3. add at the root
        add(&arch, &[src.join("b.txt")], "", opts, &mut |_| {}, &|| false).unwrap();
        assert!(paths_of(&arch, opts).iter().any(|p| p == "b.txt"));

        // 4. content survives the rewrite
        let dest = out.join("d1");
        extract_with(&arch, &dest, opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("proje/sub/ek/x.txt")).unwrap(), b"yeni x");
        assert_eq!(fs::read(dest.join("proje/sub/b (2).txt")).unwrap(), b"yeni b");
        assert_eq!(fs::read(dest.join("proje/sub/b.txt")).unwrap(), b"ikinci");
        assert_eq!(fs::read(dest.join("proje/big.bin")).unwrap(), fs::read(root.join("big.bin")).unwrap());
        assert_eq!(fs::read(dest.join("proje/sifir.txt")).unwrap(), b"");
        assert_eq!(fs::read(dest.join("proje/sub/deep/c.txt")).unwrap(), "çğüşiö unicode içerik".as_bytes());
        assert!(dest.join("proje/empty").is_dir());

        // 4b. asked: a replaced file takes the old one's place, a folder goes into the one there, a skipped one stays out
        let clashes = add_clashes(&arch, &[src.join("b.txt"), src.join("ek"), src.join("yok.txt")], "proje/sub", opts).unwrap();
        let names: Vec<(&str, bool)> = clashes.iter().map(|(n, e)| (n.as_str(), e.is_dir)).collect();
        assert_eq!(names, [("b.txt", false), ("ek", true)], "{name}");
        fs::write(src.join("b.txt"), "yerine b").unwrap();
        fs::remove_file(src.join("ek/a.txt")).unwrap();
        let count = paths_of(&arch, opts).len();
        let st = add_with(&arch, &[src.join("b.txt"), src.join("ek")], "proje/sub", opts, &|_| Taken::Replace, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.renamed, 0, "{name}: {st:?}");
        let now = paths_of(&arch, opts);
        assert!(now.iter().any(|p| p == "proje/sub/ek/x.txt") && now.iter().any(|p| p == "proje/sub/ek/a.txt"), "{name}: {now:?}");
        assert_eq!(now.len(), count, "{name}: the old ek/a.txt stayed, nothing was doubled: {now:?}");
        let st = add_with(&arch, &[src.join("b.txt")], "proje/sub", opts, &|_| Taken::Skip, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.added_files, 0, "{name}");
        let dest = out.join("d1b");
        extract_with(&arch, &dest, opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(dest.join("proje/sub/b.txt")).unwrap(), b"yerine b", "{name}");
        fs::write(src.join("ek/a.txt"), "yeni a").unwrap();

        // 5. delete a folder (everything below) and a file
        let bytes_before = fs::read(&arch).unwrap();
        let st = delete(&arch, &["proje/sub".into(), "proje/a.txt".into()], opts, &mut |_| {}, &|| false).unwrap();
        assert!(st.removed >= 6, "{name}: {st:?}");
        let left = paths_of(&arch, opts);
        assert!(!left.iter().any(|p| p.starts_with("proje/sub") || p == "proje/a.txt"), "{name}: {left:?}");
        assert!(left.iter().any(|p| p == "proje/big.bin") && left.iter().any(|p| p == "b.txt"), "{name}: {left:?}");
        let dest = out.join("d2");
        extract_with(&arch, &dest, opts, &mut |_| {}, &|| false).unwrap();
        assert!(!dest.join("proje/sub").exists() && !dest.join("proje/a.txt").exists());
        assert_eq!(fs::read(dest.join("proje/big.bin")).unwrap().len(), 700_000);
        assert_ne!(fs::read(&arch).unwrap(), bytes_before);

        // 6. nothing matches: archive untouched, no .part
        let same = fs::read(&arch).unwrap();
        let st = delete(&arch, &["yok/boyle/bir/yol".into()], opts, &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.removed, 0);
        assert_eq!(fs::read(&arch).unwrap(), same);

        // 7. cancellation keeps the original and leaves no .part
        let e = add(&arch, &[src.join("ek")], "", opts, &mut |_| {}, &|| true).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some(), "{name}: {e:?}");
        let e = delete(&arch, &["proje".into()], opts, &mut |_| {}, &|| true).unwrap_err();
        assert!(e.downcast_ref::<Cancelled>().is_some(), "{name}: {e:?}");
        assert_eq!(fs::read(&arch).unwrap(), same);
        assert!(!out.join(format!("{name}.rustyfiles.part")).exists());
        assert_eq!(fs::read_dir(&out).unwrap().filter(|e| e.as_ref().unwrap().path().is_file()).count(), 1);

        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&src);
        let _ = fs::remove_dir_all(&out);
    }

    fn make_with(format: Format) -> impl Fn(&Path, &Path) {
        move |arch, root| {
            compress(&[root.to_path_buf()], arch, format, 3, &mut |_| {}, &|| false).unwrap();
        }
    }

    #[test]
    fn edit_zip() {
        edit_roundtrip("e.zip", &make_with(Format::Zip), &Options::default());
    }

    #[test]
    fn edit_7z() {
        edit_roundtrip("e.7z", &make_with(Format::SevenZ), &Options::default());
    }

    #[test]
    fn edit_tar_zst() {
        edit_roundtrip("e.tar.zst", &make_with(Format::TarZst), &Options::default());
    }

    /// tar packs a file with two names (hard links) once, the second name only says so: that file was missing after the extraction.
    #[test]
    fn a_second_name_of_a_file_in_a_tar_comes_out_too() {
        let d = tmp("tarhard");
        let arch = d.join("a.tar");
        let mut tb = tar::Builder::new(File::create(&arch).unwrap());
        let mut put = |name: &str, link: Option<&str>, data: &[u8]| {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o644);
            h.set_mtime(1_600_000_000);
            h.set_size(data.len() as u64);
            match link {
                Some(to) => {
                    h.set_entry_type(tar::EntryType::Link);
                    tb.append_link(&mut h, name, to).unwrap();
                }
                None => tb.append_data(&mut h, name, data).unwrap(),
            }
        };
        put("p/one.txt", None, b"content");
        put("p/sub/two.txt", Some("p/one.txt"), b"");
        put("p/lost.txt", Some("p/not here.txt"), b"");
        drop(put);
        tb.into_inner().unwrap();
        let out = d.join("out");
        let st = extract(&arch, &out, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(out.join("p/one.txt")).unwrap(), b"content");
        assert_eq!(fs::read(out.join("p/sub/two.txt")).unwrap(), b"content");
        assert_eq!((st.files, st.skipped), (2, 1), "the one that leads nowhere is counted");
        // the name is somebody else's: their words are not taken for the archive's
        let taken = d.join("taken");
        fs::create_dir_all(taken.join("p")).unwrap();
        fs::write(taken.join("p/one.txt"), b"theirs").unwrap();
        let st = extract(&arch, &taken, &mut |_| {}, &|| false).unwrap();
        assert!(!taken.join("p/sub/two.txt").exists());
        assert_eq!((st.files, st.skipped), (1, 2));
        let _ = fs::remove_dir_all(&d);
    }

    /// tar.bz2 (we don't create it): made here with the tar + bzip2 crates, then the same
    /// list / extract / add / delete round trip as the others.
    #[test]
    fn edit_tar_bz2() {
        let make = |arch: &Path, root: &Path| {
            let f = fs::File::create(arch).unwrap();
            let enc = bzip2::write::BzEncoder::new(f, bzip2::Compression::new(6));
            let mut b = tar::Builder::new(enc);
            let name = root.file_name().unwrap().to_string_lossy().into_owned();
            b.append_dir_all(&name, root).unwrap();
            b.into_inner().unwrap().finish().unwrap();
        };
        edit_roundtrip("e.tar.bz2", &make, &Options::default());
    }

    #[test]
    fn single_bz2_file() {
        let d = tmp("bz2one");
        let arch = d.join("not defteri.txt.bz2");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 97) as u8).collect();
        let mut enc = bzip2::write::BzEncoder::new(fs::File::create(&arch).unwrap(), bzip2::Compression::new(9));
        std::io::Write::write_all(&mut enc, &data).unwrap();
        enc.finish().unwrap();
        assert!(is_supported(&arch));
        let out = d.join("çıktı");
        extract(&arch, &out, &mut |_| {}, &|| false).unwrap();
        assert_eq!(fs::read(out.join("not defteri.txt")).unwrap(), data);
        let _ = fs::remove_dir_all(&d);
    }

    /// A symbolic link in a tar was extracted but missing from the list, so a file added under its name came in as a second one.
    #[test]
    fn a_tar_lists_its_links_as_a_zip_does() {
        let d = tmp("tarlinks");
        let arch = d.join("a.tar");
        let mut tb = tar::Builder::new(File::create(&arch).unwrap());
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        tb.append_link(&mut h, "latest", "v2/app").unwrap();
        tb.into_inner().unwrap();
        let e = list(&arch).unwrap();
        assert_eq!(e.iter().map(|e| (e.path.as_str(), e.size, e.is_dir, e.is_link)).collect::<Vec<_>>(), [("latest", 6, false, true)]);
        fs::write(d.join("latest"), b"a file").unwrap();
        let st = add(&arch, &[d.join("latest")], "", &Options::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.renamed, 1);
        let names: Vec<String> = list(&arch).unwrap().into_iter().map(|e| e.path).collect();
        assert_eq!(names, ["latest", "latest (2)"]);
        let _ = fs::remove_dir_all(&d);
    }

    /// The second name of a file (a hard link) was extracted but missing from the list: a file nobody could see, open or delete.
    #[test]
    fn a_tar_lists_the_second_names_of_its_files() {
        // name=content, or name>the file it is a name of
        let tar = |name: &str, members: &[(&[u8], &str)]| {
            let arch = tmp("tarsecond").join(name);
            let mut tb = tar::Builder::new(File::create(&arch).unwrap());
            for (name, what) in members {
                let mut h = tar::Header::new_gnu();
                h.set_mode(0o644);
                h.set_mtime(1_600_000_000);
                let g = h.as_gnu_mut().unwrap();
                g.name[..name.len()].copy_from_slice(name);
                let data = what.strip_prefix('=').unwrap_or("");
                if let Some(to) = what.strip_prefix('>') {
                    g.linkname[..to.len()].copy_from_slice(to.as_bytes());
                    h.set_entry_type(tar::EntryType::Link);
                }
                h.set_size(data.len() as u64);
                h.set_cksum();
                tb.append(&h, data.as_bytes()).unwrap();
            }
            tb.into_inner().unwrap();
            arch
        };
        let arch = tar("a.tar", &[
            (b"./p/early", ">p/one"), (b"./p/one", "=content"), (b"./p/two", ">./p/one"), (b"p/three", ">p/two"), (b"p/one", ">./p/one"), (b"p/lost", ">p/not here"), (b"p/z", "=z"),
        ]);
        let of = |arch: &Path| list(arch).unwrap().into_iter().map(|e| (e.path, e.size, e.is_link)).collect::<Vec<_>>();
        let want = [("p/early", 7, false), ("p/one", 7, false), ("p/two", 7, false), ("p/three", 7, false), ("p/lost", 0, true), ("p/z", 1, false)];
        assert_eq!(of(&arch), want.map(|(p, size, link)| (p.to_string(), size, link)));

        // each comes out by itself too, without the file it is a name of
        let d = arch.parent().unwrap();
        let only = |names: &[&str]| Options { only: names.iter().map(|n| n.to_string()).collect(), ..Default::default() };
        let take = |to: &str, names: &[&str]| {
            let out = d.join(to);
            let st = extract_with(&arch, &out, &only(names), &mut |_| {}, &|| false).unwrap();
            let mut there: Vec<String> = fs::read_dir(out.join("p")).map_or(Vec::new(), |r| r.map(|e| e.unwrap().file_name().into_string().unwrap()).collect());
            there.sort();
            for n in there.iter().filter(|n| !n.starts_with("one")) {
                assert_eq!(fs::read(out.join("p").join(n)).unwrap(), b"content", "{n}");
            }
            (there.join(" "), st.files, st.skipped)
        };
        for name in ["early", "two", "three"] {
            assert_eq!(take(name, &[&format!("p/{name}")]), (name.to_string(), 1, 0));
        }
        assert_eq!(take("both", &["p/two", "p/three"]), ("three two".into(), 2, 0));
        assert_eq!(take("lost", &["p/lost"]), (String::new(), 0, 1));
        // a name that is taken: the others get the archive's words, not those of the file there
        fs::create_dir_all(d.join("taken/p")).unwrap();
        for n in ["three", "two"] {
            fs::write(d.join("taken/p").join(n), b"content").unwrap();
        }
        assert_eq!(take("taken", &["p/early", "p/two", "p/three"]), ("early three three (2) two two (2)".into(), 3, 0));

        // a file added under a second name gets a number, as beside any file
        fs::create_dir_all(d.join("new")).unwrap();
        fs::write(d.join("new/two"), b"new").unwrap();
        let st = add(&arch, &[d.join("new/two")], "p", &Options::default(), &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.renamed, 1);
        assert!(of(&arch).contains(&("p/two".into(), 7, false)) && of(&arch).contains(&("p/two (2)".into(), 3, false)));

        // names that are not UTF-8: each leads to its own file
        let old = tar("old.tar", &[(b"M\xf6ller", "=1"), (b"M\xfcller", "=22"), (b"second", ">x")]);
        let mut raw = fs::read(&old).unwrap();
        let at = 4 * 512;
        raw[at + 157..at + 163].copy_from_slice(b"M\xfcller");
        let sum: u32 = raw[at..at + 512].iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { 32 } else { *b as u32 }).sum();
        raw[at + 148..at + 156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        fs::write(&old, raw).unwrap();
        assert_eq!(of(&old)[2], ("second".into(), 2, false));

        // no second names: the sizes are the ones in the tar, as they were
        let plain = tar("plain.tar", &[(b"./p/one", "=content"), (b"p/two", "=zz")]);
        assert_eq!(of(&plain), [("p/one".into(), 7, false), ("p/two".into(), 2, false)]);
        let _ = fs::remove_dir_all(plain.parent().unwrap());
        let _ = fs::remove_dir_all(d);
        let _ = fs::remove_dir_all(old.parent().unwrap());
    }

    #[test]
    fn edit_tar_family() {
        for (name, kind) in [("e.tar", "tar"), ("e.tar.gz", "tar.gz"), ("e.tar.xz", "tar.xz")] {
            edit_roundtrip(name, &|arch, root| make_tar_variant(arch, kind, root), &Options::default());
        }
    }

    #[test]
    fn edit_encrypted_archives_keep_protection() {
        let pw = pw_opts("edit-pw");
        for (name, format) in [("p.zip", Format::Zip), ("p.7z", Format::SevenZ)] {
            let co = CompressOptions { password: Some("edit-pw".into()), ..Default::default() };
            edit_roundtrip(name, &|arch, root| {
                compress_with(&[root.to_path_buf()], arch, format, 3, &co, &mut |_| {}, &|| false).unwrap();
            }, &pw);

            // protection state survives an edit; wrong password leaves the archive alone
            let root = make_tree();
            let out = tmp("editpw");
            let arch = out.join(name);
            compress_with(&[root.clone()], &arch, format, 3, &co, &mut |_| {}, &|| false).unwrap();
            let src = out.join("n.txt");
            fs::write(&src, "gizli ek").unwrap();
            let orig = fs::read(&arch).unwrap();
            let bad = pw_opts("yanlis");
            if format == Format::SevenZ {
                let e = add(&arch, &[src.clone()], "", &bad, &mut |_| {}, &|| false).unwrap_err();
                assert!(is_pw(&e, PasswordError::Wrong), "{e:?}");
                let e = add(&arch, &[src.clone()], "", &Options::default(), &mut |_| {}, &|| false).unwrap_err();
                assert!(is_pw(&e, PasswordError::Required), "{e:?}");
                assert_eq!(fs::read(&arch).unwrap(), orig);
            }
            add(&arch, &[src.clone()], "proje", &pw, &mut |_| {}, &|| false).unwrap();
            assert!(needs_password(&arch).unwrap(), "{name}");
            let dest = out.join("d");
            let e = extract(&arch, &dest, &mut |_| {}, &|| false).unwrap_err();
            assert!(is_pw(&e, PasswordError::Required), "{name}: {e:?}");
            extract_with(&arch, &dest, &pw, &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(dest.join("proje/n.txt")).unwrap(), b"gizli ek");
            assert_eq!(fs::read(dest.join("proje/a.txt")).unwrap(), b"merhaba dunya");
            let _ = fs::remove_dir_all(root.parent().unwrap());
            let _ = fs::remove_dir_all(&out);
        }
    }

    #[test]
    fn edit_unprotected_archive_stays_unprotected() {
        let root = make_tree();
        let out = tmp("editnopw");
        let pw = pw_opts("x");
        for (name, format) in [("a.zip", Format::Zip), ("a.7z", Format::SevenZ)] {
            let arch = out.join(name);
            compress(&[root.clone()], &arch, format, 3, &mut |_| {}, &|| false).unwrap();
            add(&arch, &[root.join("a.txt")], "", &pw, &mut |_| {}, &|| false).unwrap();
            assert!(!needs_password(&arch).unwrap(), "{name}");
        }
        let _ = fs::remove_dir_all(root.parent().unwrap());
        let _ = fs::remove_dir_all(&out);
    }

    #[test]
    fn edit_rejects_unsupported_formats() {
        let out = tmp("editno");
        let gz = out.join("not.txt.gz");
        {
            let mut e = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::default());
            e.write_all(b"x").unwrap();
            e.finish().unwrap();
        }
        fs::write(out.join("r.rar"), rar::fixture::volume(&[rar::fixture::Item::File("a", b"a")], 0, false)).unwrap();
        fs::write(out.join("d.iso"), b"x").unwrap();
        fs::write(out.join("s.zip.001"), b"PK\x03\x04").unwrap();
        let src = out.join("n.txt");
        fs::write(&src, "x").unwrap();
        for f in ["not.txt.gz", "r.rar", "d.iso", "s.zip.001", "yok.docx"] {
            let p = out.join(f);
            assert!(!is_editable(&p), "{f}");
            let e = add(&p, &[src.clone()], "", &Options::default(), &mut |_| {}, &|| false).unwrap_err();
            assert!(e.to_string().contains("düzenlenemez"), "{f}: {e}");
            let e = delete(&p, &["a".into()], &Options::default(), &mut |_| {}, &|| false).unwrap_err();
            assert!(e.to_string().contains("düzenlenemez"), "{f}: {e}");
        }
        assert!(is_editable(Path::new("x.zip")) && is_editable(Path::new("x.TAR.XZ")) && is_editable(Path::new("x.7z")));
        let _ = fs::remove_dir_all(&out);
    }

    /// "Data.zip" packed into a "data.zip" beside it was taken for the archive being written and left out (issue #8542).
    #[cfg(target_os = "linux")]
    #[test]
    fn an_archive_whose_name_differs_only_in_case_is_packed_too() {
        let dir = tmp("other-case");
        fs::write(dir.join("notes.txt"), b"notes").unwrap();
        for format in [Format::Zip, Format::SevenZ, Format::Tar] {
            let arch = dir.join(format!("data.{}", format.extension()));
            let other = dir.join(format!("Data.{}", format.extension()));
            fs::write(&other, b"another file").unwrap();
            let made = compress(&[other.clone(), dir.join("notes.txt")], &arch, format, 5, &mut |_| {}, &|| false).unwrap();
            assert_eq!((made.path.clone(), made.files), (arch.clone(), 2), "{format:?}");
            // the archive itself still never goes into itself, and the other one can be added later
            let name = other.file_name().unwrap().to_string_lossy().into_owned();
            delete(&arch, &[name.clone()], &Options::default(), &mut |_| {}, &|| false).unwrap();
            let st = add(&arch, &[other, arch.clone()], "", &Options::default(), &mut |_| {}, &|| false).unwrap();
            assert_eq!(st.added_files, 1, "{format:?}");
            let to = dir.join("out");
            extract(&arch, &to, &mut |_| {}, &|| false).unwrap();
            assert_eq!(fs::read(to.join(&name)).unwrap(), b"another file", "{format:?}");
            assert_eq!(fs::read_dir(&to).unwrap().count(), 2, "{format:?}");
            fs::remove_dir_all(&to).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// "README" and "readme" picked together became "README" and "readme (2)" in the archive, but both kept their names when their folder
    /// was packed (issue #8553).
    #[cfg(target_os = "linux")]
    #[test]
    fn picked_files_whose_names_differ_only_in_case_keep_them_in_the_archive() {
        let dir = tmp("letter-case");
        fs::create_dir_all(dir.join("other")).unwrap();
        for (name, text) in [("xt_DSCP.c", "big"), ("xt_dscp.c", "small"), ("other/xt_dscp.c", "elsewhere")] {
            fs::write(dir.join(name), text).unwrap();
        }
        let picked = ["xt_DSCP.c", "xt_dscp.c", "other/xt_dscp.c"].map(|n| dir.join(n));
        for format in [Format::Zip, Format::SevenZ, Format::Tar, Format::TarGz, Format::TarZst] {
            let arch = dir.join(format!("picked.{}", format.extension()));
            compress(&picked, &arch, format, 5, &mut |_| {}, &|| false).unwrap();
            let to = dir.join("out");
            extract(&arch, &to, &mut |_| {}, &|| false).unwrap();
            // (two of one name from two folders still both come in, one with a number)
            for (name, text) in [("xt_DSCP.c", "big"), ("xt_dscp.c", "small"), ("xt_dscp (2).c", "elsewhere")] {
                assert_eq!(fs::read_to_string(to.join(name)).unwrap(), text, "{format:?} {name}");
            }
            fs::remove_dir_all(&to).unwrap();
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_never_adds_archive_to_itself() {
        let root = make_tree();
        let arch = root.join("kendi.zip");
        compress(&[root.join("a.txt")], &arch, Format::Zip, 3, &mut |_| {}, &|| false).unwrap();
        // adding the folder that contains the archive must skip the archive itself
        add(&arch, &[root.clone()], "", &Options::default(), &mut |_| {}, &|| false).unwrap();
        let l = paths_of(&arch, &Options::default());
        assert!(!l.iter().any(|p| p.ends_with("kendi.zip")), "{l:?}");
        assert!(l.iter().any(|p| p == "proje/sub/b.txt"), "{l:?}");
        let _ = fs::remove_dir_all(root.parent().unwrap());
    }

    #[test]
    fn formats_listed() {
        assert!(formats().contains(&"7z") && formats().contains(&"tar.zst"));
        assert!(is_supported(Path::new("a.TAR.GZ")) && !is_supported(Path::new("a.docx")));
        for zip in ["burp.jar", "app.APK", "pkg.1.0.nupkg", "ext.vsix"] {
            assert_eq!(kind_of(Path::new(zip)), Some(Kind::Zip), "{zip}");
        }
    }

    /// `tar -czf backup.tar folder` makes such a file, and so does a browser that unpacks a .tar.gz while it saves it (issue #8543).
    #[test]
    fn a_tar_opens_whatever_compression_its_name_says() {
        let dir = tmp("tar-misnamed");
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::write(dir.join("b.txt"), b"more").unwrap();
        let plain = dir.join("plain.tar");
        compress(&[dir.join("a.txt")], &plain, Format::Tar, 5, &mut |_| {}, &|| false).unwrap();
        let tar = fs::read(&plain).unwrap();
        let packed = |kind: Kind| -> Vec<u8> {
            match kind {
                Kind::TarGz => {
                    let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                    w.write_all(&tar).unwrap();
                    w.finish().unwrap()
                }
                Kind::TarZst => zstd::encode_all(&tar[..], 1).unwrap(),
                Kind::TarXz => {
                    let mut w = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
                    w.write_all(&tar).unwrap();
                    w.finish().unwrap()
                }
                Kind::TarBz2 => {
                    let mut w = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
                    w.write_all(&tar).unwrap();
                    w.finish().unwrap()
                }
                _ => tar.clone(),
            }
        };
        let kinds = [Kind::Tar, Kind::TarGz, Kind::TarZst, Kind::TarXz, Kind::TarBz2];
        for ext in ["tar", "tgz", "tar.gz", "tar.zst", "tar.xz", "tar.bz2", "tar.001"] {
            for kind in kinds {
                let arch = dir.join(format!("backup.{ext}"));
                fs::write(&arch, packed(kind)).unwrap();
                let what = format!("{kind:?} called .{ext}");
                let names = list(&arch).unwrap_or_else(|e| panic!("{what}: {e:#}"));
                assert_eq!(names.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["a.txt"], "{what}");
                let to = dir.join("out");
                extract(&arch, &to, &mut |_| {}, &|| false).unwrap_or_else(|e| panic!("{what}: {e:#}"));
                assert_eq!(fs::read(to.join("a.txt")).unwrap(), b"hello", "{what}");
                fs::remove_dir_all(&to).unwrap();
                if ext == "tar.001" {
                    continue;
                }
                // a change keeps the compression it has
                add(&arch, &[dir.join("b.txt")], "", &Options::default(), &mut |_| {}, &|| false).unwrap_or_else(|e| panic!("{what}: {e:#}"));
                assert_eq!(kind_of(&arch), Some(kind), "{what}");
                assert_eq!(list(&arch).unwrap().len(), 2, "{what}");
            }
        }
        // a tar from before the "ustar" mark says nothing: the name decides, also when a file in it is called like a bzip2 file starts
        let old = dir.join("old.tar");
        fs::write(&old, [&b"BZh9.txt"[..], &[0; 504]].concat()).unwrap();
        assert_eq!(kind_of(&old), Some(Kind::Tar));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_supported_name_matches_extensions_without_disk_io() {
        for ok in [
            "archive.zip",
            "a.TAR.GZ",
            "book.cbz",
            "comic.CBR",
            "issue.cb7",
            "pack.7z.001",
            "pack.zip.001",
            "old.r00",
            "backup.tar (2).gz",
        ] {
            assert!(is_supported_name(ok), "expected supported: {ok}");
        }
        for no in [
            "report.docx",
            "pack.7z.002",
            "split.001",
            "photo.001",
            "data.001",
            "split.002",
            ".001",
            ".zip",
            "README",
        ] {
            assert!(!is_supported_name(no), "expected unsupported: {no}");
        }
    }

    #[test]
    fn zip_entry_size_sum_saturates_instead_of_overflowing() {
        let dir = tmp("zip64-overflow");
        let zip_path = dir.join("overflow.zip");
        let dest = dir.join("out");
        let fake_size: u64 = 0x8000_0000_0000_0000;

        let make_zip = |method: u16, path: &Path| {
            let mut buf = Vec::new();
            let mut cd = Vec::new();
            for name in [b"a.bin", b"b.bin"] {
                let local_off = buf.len() as u32;
                let mut extra = Vec::new();
                extra.extend_from_slice(&0x0001u16.to_le_bytes()); // ZIP64 extra field id
                extra.extend_from_slice(&16u16.to_le_bytes()); // uncompressed + compressed size
                extra.extend_from_slice(&fake_size.to_le_bytes());
                extra.extend_from_slice(&0u64.to_le_bytes());

                buf.extend_from_slice(b"PK\x03\x04");
                buf.extend_from_slice(&45u16.to_le_bytes());
                buf.extend_from_slice(&0u16.to_le_bytes());
                buf.extend_from_slice(&method.to_le_bytes());
                buf.extend_from_slice(&0u16.to_le_bytes());
                buf.extend_from_slice(&0u16.to_le_bytes());
                buf.extend_from_slice(&0u32.to_le_bytes());
                buf.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                buf.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
                buf.extend_from_slice(&(extra.len() as u16).to_le_bytes());
                buf.extend_from_slice(name);
                buf.extend_from_slice(&extra);

                cd.extend_from_slice(b"PK\x01\x02");
                cd.extend_from_slice(&45u16.to_le_bytes());
                cd.extend_from_slice(&45u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&method.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u32.to_le_bytes());
                cd.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                cd.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
                cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
                cd.extend_from_slice(&(extra.len() as u16).to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u16.to_le_bytes());
                cd.extend_from_slice(&0u32.to_le_bytes());
                cd.extend_from_slice(&local_off.to_le_bytes());
                cd.extend_from_slice(name);
                cd.extend_from_slice(&extra);
            }
            let cd_off = buf.len() as u32;
            buf.extend_from_slice(&cd);
            buf.extend_from_slice(b"PK\x05\x06");
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&2u16.to_le_bytes());
            buf.extend_from_slice(&2u16.to_le_bytes());
            buf.extend_from_slice(&(cd.len() as u32).to_le_bytes());
            buf.extend_from_slice(&cd_off.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            fs::write(path, buf).unwrap();
        };

        // Method 0 (store) exercises own::extract; method 1 (Shrink, unsupported by rarchive) exercises zip::ZipArchive fallback.
        make_zip(0, &zip_path);
        assert!(own_zip(&zip_path, &Options::default()).is_some(), "expected own::extract path");
        let res = extract_zip(&zip_path, &dest, &Options::default(), &collision::CollisionFilter::default(), &mut |_| {}, &|| false);
        assert!(res.is_err(), "crafted ZIP64 (own::extract) must fail cleanly without panicking");

        make_zip(1, &zip_path);
        assert!(own_zip(&zip_path, &Options::default()).is_none(), "expected zip::ZipArchive fallback path");
        let res = extract_zip(&zip_path, &dest, &Options::default(), &collision::CollisionFilter::default(), &mut |_| {}, &|| false);
        assert!(res.is_err(), "crafted ZIP64 (zip fallback) must fail cleanly without panicking");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod collect_tests {
    use super::{Item, collect, sz_entry};

    #[test]
    fn a_7z_entry_from_collected_fields_matches_from_path() {
        let d = std::env::temp_dir().join(format!("rf-sz-entry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub/a.txt"), b"x").unwrap();
        for (path, name, is_dir) in [(d.join("sub/a.txt"), "sub/a.txt", false), (d.join("sub"), "sub", true)] {
            let m = std::fs::symlink_metadata(&path).unwrap();
            let item = Item { path: path.clone(), name: name.into(), is_dir, size: m.len(), mtime: m.modified().ok(), created: m.created().ok(), accessed: m.accessed().ok(), mode: 0 };
            let e = sz_entry(&item);
            let f = sevenz_rust2::ArchiveEntry::from_path(&path, name.into());
            assert_eq!((&e.name, e.has_stream, e.is_directory), (&f.name, f.has_stream, f.is_directory));
            assert_eq!((e.has_last_modified_date, e.last_modified_date), (f.has_last_modified_date, f.last_modified_date));
            assert_eq!((e.has_creation_date, e.creation_date), (f.has_creation_date, f.creation_date));
            assert_eq!((e.has_access_date, e.access_date), (f.has_access_date, f.access_date));
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn collecting_a_deep_folder_keeps_its_order() {
        let d = std::env::temp_dir().join(format!("rf-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut deep = d.join("root");
        for i in 0..200 {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("a.txt"), b"x").unwrap();
        std::fs::write(d.join("root/z.txt"), b"x").unwrap();
        let items = collect(&[d.join("root")], &[]).unwrap();
        assert_eq!(items.len(), 203);
        assert_eq!(items[0].name, "root");
        assert_eq!(items[1].name, "root/d0");
        assert!(items[201].name.ends_with("d199/a.txt"), "{}", items[201].name);
        assert_eq!(items[202].name, "root/z.txt");
        let _ = std::fs::remove_dir_all(&d);
    }
}
