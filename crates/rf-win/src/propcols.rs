//! The Windows property system as columns: the list of properties the system knows (canonical and
//! display names in the UI language), and a reader that fetches the values of chosen properties for
//! files, in batches, cancellable, with a time limit per file.
//!
//! Why `IPropertyStore` and not `IShellFolder2::GetDetailsEx`: one store per file gives every chosen
//! property for the price of one open (a handler is created once, not once per column), the values
//! come typed (a `PROPVARIANT`, so numbers and dates can be ordered as numbers and dates) and
//! `PSFormatForDisplayAlloc` turns the same variant into the text Explorer shows for it. `GetDetailsEx`
//! needs the parent folder bound and a child ID list built per file, hands back text for the column
//! provider's own idea of the property and a variant that is not always the typed value, and it is a
//! property of that one folder (a plain folder's columns, not a property of the file).
//!
//! Online-only files (OneDrive and other placeholders) are never opened: opening a property handler
//! reads the file, and a read downloads it. They get no value at all. The store is opened with
//! `GPS_BESTEFFORT` (a handler that fails still gives the file system's own properties), `GPS_NO_OPLOCK`
//! (reading does not take the file's opportunistic lock, so a program writing the file is not made to
//! wait) and without `GPS_OPENSLOWITEM` (a slow item, such as one on a slow share, is not forced open).
//!
//! All shell calls go through the shell thread ([`crate::sta`]): a worker thread that called the shell
//! itself would become an apartment that never pumps messages (see `sta::call`'s doc comment). The
//! wait for the thread's turn and the time a file takes are limited separately ([`call_timed`]).
//!
//! Nothing here runs unless the caller asks: no thread is started until the first job is queued.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use rf_core::attrs;
use rf_core::media_duration::MediaProbe;
use rf_core::propcols::{PropCell, PropKind, PropValue};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantToBoolean, PropVariantToDouble, PropVariantToFileTime, PropVariantToInt64, PropVariantToUInt64,
};
use windows::Win32::System::Variant::{
    PSTF_UTC, VT_BOOL, VT_FILETIME, VT_I1, VT_I2, VT_I4, VT_I8, VT_INT, VT_NULL, VT_R4, VT_R8, VT_UI1, VT_UI2, VT_UI4, VT_UI8, VT_UINT,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GETPROPERTYSTOREFLAGS, GPS_BESTEFFORT, GPS_NO_OPLOCK, IPropertyDescription, IPropertyDescriptionList, IPropertyStore, PDEF_COLUMN,
    PDEF_VIEWABLE, PDFF_DEFAULT, PDTF_MASK_ALL, PDTF_MULTIPLEVALUES, PDVF_HIDDEN, PROPDESC_ENUMFILTER, PSEnumeratePropertyDescriptions,
    PSFormatForDisplayAlloc, PSGetPropertyDescriptionByName, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::wide::wide;

// ------------------------------------------------------------------ pure helpers

/// The kind of value a property holds, from the `VARTYPE` its description gives.
pub fn kind_of_vartype(vt: u16) -> PropKind {
    // lists and arrays are shown as text ("a; b")
    if vt & 0xf000 != 0 {
        return PropKind::Text;
    }
    match vt {
        2..=6 | 16..=23 => PropKind::Number,
        11 => PropKind::Bool,
        64 => PropKind::DateTime,
        _ => PropKind::Text,
    }
}

/// A file Windows keeps in the cloud (or on a slow medium): reading its properties would read the file.
pub fn is_online_only(attributes: u32) -> bool {
    attributes & (attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS) != 0
}

/// 100-nanosecond ticks since 1601 -> Unix milliseconds (0 stays 0: no time).
pub fn filetime_to_unix_ms(ticks: u64) -> i64 {
    if ticks == 0 {
        return 0;
    }
    (ticks / 10_000) as i64 - 11_644_473_600_000
}

// ------------------------------------------------------------------ the list of properties

/// One property of the system's schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropInfo {
    pub canonical: String,
    /// The name in the UI language ("Uzunluk", "Çekim tarihi").
    pub display: String,
    pub kind: PropKind,
    /// A width that suits the property, in pixels.
    pub default_width: u16,
    /// The property holds a list (authors, tags).
    pub multiple: bool,
}

/// Which properties to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// Everything the system shows anywhere (Explorer's Details tab).
    Viewable,
    /// Only the ones that carry a column definition.
    Column,
}

fn take_pwstr(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn info_of(d: &IPropertyDescription) -> Option<PropInfo> {
    unsafe {
        let canonical = take_pwstr(d.GetCanonicalName().ok()?);
        let display = take_pwstr(d.GetDisplayName().ok()?);
        if canonical.is_empty() || display.trim().is_empty() {
            return None;
        }
        if d.GetViewFlags().is_ok_and(|f| f.0 & PDVF_HIDDEN.0 != 0) {
            return None;
        }
        let kind = kind_of_vartype(d.GetPropertyType().unwrap_or(0));
        let multiple = d.GetTypeFlags(PDTF_MASK_ALL).is_ok_and(|f| f.0 & PDTF_MULTIPLEVALUES.0 != 0);
        // the schema gives characters; seven pixels a character and some padding suits the 14 px text
        let chars = d.GetDefaultColumnWidth().unwrap_or(0);
        let default_width = if chars == 0 { rf_core::propcols::DEFAULT_WIDTH } else { (chars * 7 + 16).clamp(90, 260) as u16 };
        Some(PropInfo { canonical, display: display.trim().to_string(), kind, default_width, multiple })
    }
}

fn enumerate(filter: PROPDESC_ENUMFILTER) -> Vec<PropInfo> {
    let mut raw = std::ptr::null_mut();
    let list: IPropertyDescriptionList = unsafe {
        if PSEnumeratePropertyDescriptions(filter, &IPropertyDescriptionList::IID, &mut raw).is_err() || raw.is_null() {
            return Vec::new();
        }
        IPropertyDescriptionList::from_raw(raw)
    };
    let n = unsafe { list.GetCount().unwrap_or(0) };
    let mut out: Vec<PropInfo> = (0..n)
        .filter_map(|i| {
            let d: IPropertyDescription = unsafe { list.GetAt(i).ok()? };
            info_of(&d)
        })
        .collect();
    // by display name, case folded; a property listed twice keeps one row
    out.sort_by_cached_key(|p| (rf_core::sort::lower(&p.display), p.canonical.clone()));
    out.dedup_by(|a, b| a.canonical == b.canonical);
    out
}

/// The properties the system lists, by display name. Blocks (the schema is loaded on first use):
/// never call it on the UI thread.
pub fn list_properties(which: Listing) -> Vec<PropInfo> {
    let filter = match which {
        Listing::Viewable => PDEF_VIEWABLE,
        Listing::Column => PDEF_COLUMN,
    };
    crate::sta::call(Duration::from_secs(30), move || enumerate(filter)).unwrap_or_default()
}

/// The description of each named property (None: the system does not know the name).
pub fn describe(names: &[Arc<str>]) -> Vec<Option<PropInfo>> {
    let n = names.len();
    let names: Vec<Arc<str>> = names.to_vec();
    crate::sta::call(Duration::from_secs(15), move || {
        names
            .iter()
            .map(|n| {
                let w = wide(&**n);
                let mut raw = std::ptr::null_mut();
                unsafe {
                    PSGetPropertyDescriptionByName(PCWSTR(w.as_ptr()), &IPropertyDescription::IID, &mut raw).ok()?;
                    if raw.is_null() {
                        return None;
                    }
                    info_of(&IPropertyDescription::from_raw(raw))
                }
            })
            .collect()
    })
    .unwrap_or_else(|| vec![None; n])
}

// ------------------------------------------------------------------ reading values

/// Why a file has no values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFail {
    /// The shell did not answer in time (a slow or broken handler).
    Timeout,
    /// The file is not there, is a folder, or its handler refused to open.
    Unavailable,
    /// The file is in the cloud and was not opened.
    OnlineOnly,
}

/// A place the values come from. The real one asks Windows; tests use [`FakeSource`].
pub trait PropSource: Send + Sync {
    /// The cells of `names` for the file, in the same order. Blocks, but not longer than the source's
    /// own limit.
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail>;
}

type KeyMap = Mutex<HashMap<Arc<str>, Option<PROPERTYKEY>>>;

/// The Windows property system.
pub struct SystemSource {
    limit: Duration,
    flags: GETPROPERTYSTOREFLAGS,
    keys: Arc<KeyMap>,
}

impl SystemSource {
    /// `limit`: the longest one file may take once the shell thread has started on it.
    pub fn new(limit: Duration) -> Self {
        Self { limit, flags: GPS_BESTEFFORT | GPS_NO_OPLOCK, keys: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// The same with other `GETPROPERTYSTOREFLAGS` (the probe compares flag sets).
    pub fn with_flags(limit: Duration, flags: i32) -> Self {
        Self { flags: GETPROPERTYSTOREFLAGS(flags), ..Self::new(limit) }
    }
}

fn key_of(keys: &KeyMap, name: &Arc<str>) -> Option<PROPERTYKEY> {
    if let Some(k) = keys.lock().get(name) {
        return *k;
    }
    let w = wide(&**name);
    let mut key = PROPERTYKEY::default();
    let k = unsafe { PSGetPropertyKeyFromName(PCWSTR(w.as_ptr()), &mut key) }.ok().map(|_| key);
    keys.lock().insert(name.clone(), k);
    k
}

/// A date property's value; a zero time (a handler that has no date but answers with an empty
/// FILETIME) is no value, so it sorts with the files that have none and not before every real date.
pub fn date_value(ticks: u64) -> PropValue {
    if ticks == 0 { PropValue::Empty } else { PropValue::Int(filetime_to_unix_ms(ticks)) }
}

fn value_of(pv: &PROPVARIANT, text: &str) -> PropValue {
    let vt = pv.vt();
    // lists and arrays order by their text
    if vt.0 & 0xf000 != 0 {
        return PropValue::text(text);
    }
    unsafe {
        match vt {
            VT_I1 | VT_I2 | VT_I4 | VT_I8 | VT_INT | VT_UI1 | VT_UI2 | VT_UI4 | VT_UINT => PropVariantToInt64(pv).map(PropValue::Int).unwrap_or_default(),
            VT_UI8 => PropVariantToUInt64(pv).map(|v| PropValue::Int(v.min(i64::MAX as u64) as i64)).unwrap_or_default(),
            VT_R4 | VT_R8 => PropVariantToDouble(pv).map(PropValue::float).unwrap_or_default(),
            VT_BOOL => PropVariantToBoolean(pv).map(|b| PropValue::Int(i64::from(b.as_bool()))).unwrap_or_default(),
            VT_FILETIME => PropVariantToFileTime(pv, PSTF_UTC)
                .map(|ft| date_value((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)))
                .unwrap_or_default(),
            _ => PropValue::text(text),
        }
    }
}

fn read_cell(store: &IPropertyStore, key: &PROPERTYKEY) -> PropCell {
    let Ok(pv) = (unsafe { store.GetValue(key) }) else { return PropCell::empty() };
    if pv.is_empty() || pv.vt() == VT_NULL {
        return PropCell::empty();
    }
    // the text Explorer shows for this value (units, localized dates, "a; b" lists)
    let text = unsafe {
        match PSFormatForDisplayAlloc(key, &pv, PDFF_DEFAULT) {
            Ok(s) => take_pwstr(s).trim().to_string(),
            Err(_) => String::new(),
        }
    };
    let value = value_of(&pv, &text);
    if text.is_empty() && value.is_empty() {
        return PropCell::empty();
    }
    PropCell::new(&text, value)
}

fn read_on_sta(path: &Path, names: Vec<Arc<str>>, keys: &KeyMap, flags: GETPROPERTYSTOREFLAGS) -> Result<(Vec<Arc<str>>, Vec<PropCell>), ReadFail> {
    // (the parsing name wants backslashes: a path built with a slash somewhere is not found)
    let mut w = wide(path);
    for c in w.iter_mut().filter(|c| **c == u16::from(b'/')) {
        *c = u16::from(b'\\');
    }
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(w.as_ptr()), None, flags) }.map_err(|_| ReadFail::Unavailable)?;
    Ok(read_columns(path, names, |n| match key_of(keys, n) {
        Some(k) => read_cell(&store, &k),
        None => PropCell::empty(),
    }))
}

/// Windows gives a video's width and height separately (issue 8808). Ask the same store for any missing
/// columns while it is open, so that Dimensions also works on its own and when sorting a whole folder.
fn read_columns(path: &Path, mut names: Vec<Arc<str>>, read: impl Fn(&Arc<str>) -> PropCell) -> (Vec<Arc<str>>, Vec<PropCell>) {
    use rf_core::propcols::{Category, category_of_ext};
    let mut cells: Vec<_> = names.iter().map(&read).collect();
    if names.iter().zip(&cells).any(|(n, c)| &**n == IMAGE_DIMENSIONS && cell_is_empty(c))
        && path.extension().and_then(|e| e.to_str()).and_then(category_of_ext) == Some(Category::Video)
    {
        for side in [FRAME_WIDTH, FRAME_HEIGHT] {
            if !names.iter().any(|n| &**n == side) {
                let name = Arc::from(side);
                cells.push(read(&name));
                names.push(name);
            }
        }
    }
    (names, cells)
}

/// What the file's attributes say about reading it: online-only files are never opened (a read would
/// download them) and folders have no values.
pub fn precheck(attributes: u32) -> Result<(), ReadFail> {
    if is_online_only(attributes) {
        Err(ReadFail::OnlineOnly)
    } else if attributes & attrs::DIRECTORY != 0 {
        Err(ReadFail::Unavailable)
    } else {
        Ok(())
    }
}

/// The one property a folder can answer from its own `desktop.ini` (issue 2038).
pub const COMMENT: &str = "System.Comment";

/// Explorer's star rating (0..=99 integer scale; issue 6058).
pub const RATING: &str = "System.Rating";

/// The target of a link: a shortcut answers it from the property system and an NTFS symbolic
/// link or junction from its reparse point (issue 4784).
pub const LINK_TARGET: &str = "System.Link.TargetParsingPath";

/// The text of a `desktop.ini`. Windows writes UTF 16 with a mark or the ANSI code page of the
/// machine. A Chinese note in GBK must not turn into replacement marks (issue 2038).
fn ini_text(bytes: &[u8], acp: u32) -> String {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let label = match acp {
        932 => "shift_jis".to_string(),
        936 => "gbk".to_string(),
        949 => "euc-kr".to_string(),
        950 => "big5".to_string(),
        65001 => "utf-8".to_string(),
        _ => format!("windows-{acp}"),
    };
    match encoding_rs::Encoding::for_label(label.as_bytes()) {
        Some(enc) => enc.decode(bytes).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The cells of a folder. The Comment column comes from the folder note, Rating from its
/// `desktop.ini` property set (issue 6058), and Link target from a symbolic link or junction.
/// Explorer only honours `desktop.ini` in a folder marked read only or system so only those are read.
fn folder_cells(path: &Path, attributes: u32, names: &[Arc<str>], target: Option<&Path>) -> Vec<PropCell> {
    let want_ini = attributes & (attrs::READONLY | attrs::SYSTEM) != 0 && names.iter().any(|n| &**n == COMMENT || &**n == RATING);
    let ini = want_ini.then(|| {
        std::fs::read(path.join("desktop.ini")).ok().map(|bytes| {
            let acp = unsafe { windows::Win32::Globalization::GetACP() };
            ini_text(&bytes, acp)
        })
    }).flatten();
    let note = ini.as_deref().and_then(rf_core::wintags::folder_note);
    let rating = ini.as_deref().and_then(rf_core::wintags::folder_rating);
    names
        .iter()
        .map(|n| {
            if &**n == COMMENT {
                match &note {
                    Some(text) => PropCell::new(text, PropValue::text(text)),
                    None => PropCell::empty(),
                }
            } else if &**n == RATING {
                match rating {
                    Some(r) => PropCell::new(&r.to_string(), PropValue::Int(i64::from(r))),
                    None => PropCell::empty(),
                }
            } else if &**n == LINK_TARGET {
                match target {
                    Some(t) => {
                        let text = t.to_string_lossy();
                        PropCell::new(&text, PropValue::text(&text))
                    }
                    None => PropCell::empty(),
                }
            } else {
                PropCell::empty()
            }
        })
        .collect()
}

/// The cells with the Link target cell filled from the reparse point: the property system
/// answers that column for a shortcut but not for an NTFS symbolic link or junction (issue 4784).
fn with_link_target(mut cells: Vec<PropCell>, names: &[Arc<str>], target: Option<&Path>) -> Vec<PropCell> {
    if let Some(target) = target {
        let text = target.to_string_lossy();
        for (n, cell) in names.iter().zip(&mut cells) {
            if &**n == LINK_TARGET {
                *cell = PropCell::new(&text, PropValue::text(&text));
            }
        }
    }
    cells
}

// ------------------------------------------------------------------ video values Windows left blank

/// The video properties a file's own header can answer when Windows' handler cannot (issue 2852):
/// MKV needs the optional Web Media Extensions handler and ProRes in MOV often has no frame rate
/// or bitrate from the system, so those columns stood blank although the header carries the
/// values. Only empty cells are filled, in Windows' own units, so a filled cell sorts and groups
/// exactly like one the system gave.
pub const DURATION: &str = "System.Media.Duration";
pub const FRAME_WIDTH: &str = "System.Video.FrameWidth";
pub const FRAME_HEIGHT: &str = "System.Video.FrameHeight";
pub const FRAME_RATE: &str = "System.Video.FrameRate";
pub const TOTAL_BITRATE: &str = "System.Video.TotalBitrate";

fn cell_is_empty(cell: &PropCell) -> bool {
    cell.value.is_empty() && cell.text.is_empty()
}

/// Whether any asked-for video cell came back empty.
fn video_fallback_wanted(names: &[Arc<str>], cells: &[PropCell]) -> bool {
    names.iter().zip(cells).any(|(n, c)| {
        matches!(&**n, DURATION | FRAME_WIDTH | FRAME_HEIGHT | FRAME_RATE | TOTAL_BITRATE) && cell_is_empty(c)
    })
}

/// The duration the cells already carry, in 100-nanosecond ticks.
fn duration_ticks(names: &[Arc<str>], cells: &[PropCell]) -> Option<u64> {
    names.iter().zip(cells).find_map(|(n, c)| match (&**n, &c.value) {
        (DURATION, PropValue::Int(v)) if *v > 0 => Some(*v as u64),
        _ => None,
    })
}

/// Whether the header has to be read: a size, rate or duration cell is empty, or the bitrate is
/// empty and no duration is known yet to divide the file size by.
fn video_probe_wanted(names: &[Arc<str>], cells: &[PropCell]) -> bool {
    let empty = |want: &str| names.iter().zip(cells).any(|(n, c)| &**n == want && cell_is_empty(c));
    empty(DURATION) || empty(FRAME_WIDTH) || empty(FRAME_HEIGHT) || empty(FRAME_RATE) || (empty(TOTAL_BITRATE) && duration_ticks(names, cells).is_none())
}

/// The containers the header probe reads (the same list the status bar's duration uses).
fn has_probe_ext(path: &Path) -> bool {
    const EXTS: &[&str] = &["mp4", "m4v", "mov", "m4a", "3gp", "3g2", "lrf", "mkv", "webm", "mka"];
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// "HH:MM:SS", the text Explorer shows for a duration (and the status bar already writes).
fn duration_text(ticks: u64) -> String {
    let secs = rf_core::format::duration_secs_from_100ns(ticks).unwrap_or(0);
    format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
}

/// A frame rate as a plain number ("30", "29.97"): the column's own header, in the UI language,
/// already says what it is, so no unit text of ours is added beside it.
fn frame_rate_text(milli: u32) -> String {
    let (whole, frac) = (milli / 1000, milli % 1000);
    if frac == 0 {
        return whole.to_string();
    }
    let mut text = format!("{whole}.{frac:03}");
    while text.ends_with('0') {
        text.pop();
    }
    text
}

/// The whole file's bitrate: what `System.Video.TotalBitrate` means, from size and duration.
fn total_bitrate_bps(file_size: u64, duration_100ns: u64) -> Option<u64> {
    if file_size == 0 || duration_100ns == 0 {
        return None;
    }
    let bps = u128::from(file_size) * 8 * 10_000_000 / u128::from(duration_100ns);
    (bps > 0).then(|| u64::try_from(bps).unwrap_or(u64::MAX))
}

fn int_cell(text: String, value: u64) -> PropCell {
    PropCell::new(&text, PropValue::Int(value.min(i64::MAX as u64) as i64))
}

/// Fills the empty video cells from the header probe (and the bitrate from size and duration).
/// A cell Windows answered is never touched.
pub fn fill_video_cells(names: &[Arc<str>], cells: &mut [PropCell], probe: &MediaProbe, file_size: u64) {
    for (name, cell) in names.iter().zip(cells.iter_mut()) {
        if !cell_is_empty(cell) {
            continue;
        }
        *cell = match &**name {
            DURATION => probe.duration_100ns.map_or_else(PropCell::empty, |t| int_cell(duration_text(t), t)),
            FRAME_WIDTH => probe.width.map_or_else(PropCell::empty, |w| int_cell(w.to_string(), u64::from(w))),
            FRAME_HEIGHT => probe.height.map_or_else(PropCell::empty, |h| int_cell(h.to_string(), u64::from(h))),
            FRAME_RATE => probe.frame_rate_milli.map_or_else(PropCell::empty, |f| int_cell(frame_rate_text(f), u64::from(f))),
            _ => continue,
        };
    }
    // the bitrate last: its duration may be the one just filled, or one Windows gave
    let Some(ticks) = duration_ticks(names, cells).or(probe.duration_100ns) else { return };
    let Some(bps) = total_bitrate_bps(file_size, ticks) else { return };
    for (name, cell) in names.iter().zip(cells.iter_mut()) {
        if &**name == TOTAL_BITRATE && cell_is_empty(cell) {
            *cell = int_cell(format!("{} kbps", bps.saturating_add(500) / 1000), bps);
        }
    }
}

/// After a read: fills the video cells Windows left blank from the file's own header. Runs on the
/// caller's thread, never the shell thread (parsing must not queue behind shell work) and never
/// the interface thread (the caller is a read worker). The caller has already refused
/// online-only files and folders, so the probe never downloads a placeholder (issue 2852).
fn fill_missing_video_cells(path: &Path, names: &[Arc<str>], cells: &mut [PropCell], file_size: u64) {
    if !video_fallback_wanted(names, cells) {
        return;
    }
    let probe = if video_probe_wanted(names, cells) && has_probe_ext(path) {
        rf_core::media_duration::probe(path)
    } else {
        MediaProbe::default()
    };
    fill_video_cells(names, cells, &probe, file_size);
}

// ------------------------------------------------------------------ picture sizes Windows left blank

pub const IMAGE_DIMENSIONS: &str = "System.Image.Dimensions";
pub const IMAGE_WIDTH: &str = "System.Image.HorizontalSize";
pub const IMAGE_HEIGHT: &str = "System.Image.VerticalSize";

// Windows puts these two marks around the dimensions so they read the same way in right-to-left text.
fn dimensions_cell(w: u32, h: u32) -> PropCell {
    let text = format!("\u{202a}{w} x {h}\u{202c}");
    PropCell::new(&text, PropValue::text(&text))
}

fn fill_video_dimensions(names: &[Arc<str>], cells: &mut [PropCell]) {
    let Some(i) = names.iter().zip(&*cells).position(|(n, c)| &**n == IMAGE_DIMENSIONS && cell_is_empty(c)) else { return };
    let pixels = |side: &str| names.iter().zip(&*cells).find_map(|(n, c)| match c.value {
        PropValue::Int(v) if &**n == side && v > 0 => u32::try_from(v).ok(),
        _ => None,
    });
    if let (Some(w), Some(h)) = (pixels(FRAME_WIDTH), pixels(FRAME_HEIGHT)) {
        cells[i] = dimensions_cell(w, h);
    }
}

/// After a read: fills the size of a WebP or JPEG XL picture that Windows left blank (issue 6403: Windows reads them only with an
/// optional package) from the file's own header, in Windows' own words, so that it sorts and groups with the other pictures. On
/// the caller's thread, as [`fill_missing_video_cells`]; the caller has refused online-only files.
fn fill_missing_image_cells(path: &Path, names: &[Arc<str>], cells: &mut [PropCell], limit: Duration) {
    let ours = |n: &str| matches!(n, IMAGE_DIMENSIONS | IMAGE_WIDTH | IMAGE_HEIGHT);
    if !names.iter().zip(cells.iter()).any(|(n, c)| ours(n) && cell_is_empty(c)) {
        return;
    }
    let Some((w, h)) = crate::look::decode::web_picture_size(path) else { return };
    // (the property system answers only on a thread with COM: the shell's)
    let sides = names.iter().any(|n| matches!(&**n, IMAGE_WIDTH | IMAGE_HEIGHT));
    let words = sides.then(|| call_timed(QUEUE_WAIT, limit, move || [number_text(IMAGE_WIDTH, w), number_text(IMAGE_HEIGHT, h)])).flatten();
    let [wide_text, high_text] = words.unwrap_or_default();
    for (name, cell) in names.iter().zip(cells.iter_mut()).filter(|(n, c)| ours(n) && cell_is_empty(c)) {
        *cell = match &**name {
            IMAGE_DIMENSIONS => dimensions_cell(w, h),
            _ => {
                let (px, text) = if &**name == IMAGE_WIDTH { (w, &wide_text) } else { (h, &high_text) };
                int_cell(text.clone().unwrap_or_else(|| px.to_string()), u64::from(px))
            }
        };
    }
}

/// How Windows writes the number `v` for the property `name` ("1920 pixels", in the language of Windows).
fn number_text(name: &str, v: u32) -> Option<String> {
    let w = wide(name);
    let mut key = PROPERTYKEY::default();
    unsafe {
        PSGetPropertyKeyFromName(PCWSTR(w.as_ptr()), &mut key).ok()?;
        let text = take_pwstr(PSFormatForDisplayAlloc(&key, &PROPVARIANT::from(v), PDFF_DEFAULT).ok()?);
        Some(text.trim().to_string()).filter(|t| !t.is_empty())
    }
}

/// Runs `f` on the shell thread. The two limits are kept apart: `queue_wait` is how long the job may
/// wait for its turn (the thread may be busy with a context menu, an icon or another file's handler),
/// `run_limit` how long it may take once it has started. `rf_win::sta::call` has one limit for both,
/// which charged a file for the time other shell work spent in front of it. A job that did not get
/// its turn in time is skipped when its turn comes (the file is not read for nobody). `None`: out of
/// time. Never call it from the shell thread itself (the job would wait for its own turn).
fn call_timed<R: Send + 'static>(queue_wait: Duration, run_limit: Duration, f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (tx, rx) = std::sync::mpsc::sync_channel::<R>(1);
    let skip = Arc::new(AtomicBool::new(false));
    let skip_there = skip.clone();
    crate::sta::run(move |_| {
        if skip_there.load(Ordering::SeqCst) {
            return;
        }
        let _ = started_tx.send(());
        let _ = tx.send(f());
    });
    if started_rx.recv_timeout(queue_wait).is_err() {
        skip.store(true, Ordering::SeqCst);
        return None;
    }
    rx.recv_timeout(run_limit).ok()
}

impl PropSource for SystemSource {
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
        use std::os::windows::fs::MetadataExt;
        // (asked on the caller's own thread: a placeholder's attributes are read without recalling it.
        // The caller only reads plain local folders: network shares are left out by the view, because
        // this call has no time limit of its own.)
        let mut file_size = 0;
        match std::fs::symlink_metadata(path) {
            Ok(md) => {
                file_size = md.len();
                let attributes = md.file_attributes();
                if is_online_only(attributes) {
                    return Err(ReadFail::OnlineOnly);
                }
                // the stored target of an NTFS link, read without following it: a broken link
                // still answers, and a shortcut is not a reparse point so it is left to the
                // property system (issue 4784). The ".." of a relative target are worked out by name
                // alone, without asking the disk, so the column shows and sorts by the path it means
                let target = if attributes & attrs::REPARSE_POINT != 0 && names.iter().any(|n| &**n == LINK_TARGET) {
                    crate::listing::link_target(path).map(|t| std::path::absolute(&t).unwrap_or(t))
                } else {
                    None
                };
                if attributes & attrs::DIRECTORY != 0 {
                    // a folder answers the Comment column from its note (issue 2038), Rating from
                    // its desktop.ini (issue 6058), and a folder link the Link target column (issue 4784)
                    if target.is_some() || names.iter().any(|n| &**n == COMMENT || &**n == RATING) {
                        return Ok(folder_cells(path, attributes, names, target.as_deref()));
                    }
                    return Err(ReadFail::Unavailable);
                }
                let (p, n, keys, flags) = (path.to_path_buf(), names.to_vec(), self.keys.clone(), self.flags);
                return match call_timed(QUEUE_WAIT, self.limit, move || read_on_sta(&p, n, &keys, flags)) {
                    Some(Ok((read_names, mut cells))) => {
                        fill_missing_video_cells(path, &read_names, &mut cells, file_size);
                        fill_video_dimensions(&read_names, &mut cells);
                        cells.truncate(names.len());
                        fill_missing_image_cells(path, names, &mut cells, self.limit);
                        Ok(with_link_target(cells, names, target.as_deref()))
                    }
                    // a broken link's store may not open at all: its stored target is still a value
                    Some(Err(_)) if target.is_some() => {
                        Ok(with_link_target(vec![PropCell::empty(); names.len()], names, target.as_deref()))
                    }
                    Some(Err(e)) => Err(e),
                    None => Err(ReadFail::Timeout),
                };
            }
            Err(_) => Err(ReadFail::Unavailable),
        }
    }
}

/// How long a read may wait for the shell thread's turn.
pub const QUEUE_WAIT: Duration = Duration::from_secs(10);

type FakeAnswer = dyn Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync;

/// A source made of a closure, for tests: counts its calls.
pub struct FakeSource {
    answer: Box<FakeAnswer>,
    pub calls: AtomicUsize,
}

impl FakeSource {
    pub fn new(answer: impl Fn(&Path, &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> + Send + Sync + 'static) -> Self {
        Self { answer: Box::new(answer), calls: AtomicUsize::new(0) }
    }
}

impl PropSource for FakeSource {
    fn read(&self, path: &Path, names: &[Arc<str>]) -> Result<Vec<PropCell>, ReadFail> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.answer)(path, names)
    }
}

// ------------------------------------------------------------------ a batch

/// How a batch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchEnd {
    Finished,
    Cancelled,
    /// Several files in a row did not answer in time: the rest was not tried.
    Stalled,
}

/// This many files in a row that run out of time stop a batch (the shell is stuck on something; asking
/// on would only queue more work behind it).
pub const STRIKES: usize = 3;

/// Reads `names` for each job's file, one file after another, and hands every answer to `on_result`
/// (the job's tag first). Stops between files when `cancel` is set. A file that runs out of time is
/// reported as such and the batch goes on, unless [`STRIKES`] files in a row did.
pub fn read_batch<T>(
    src: &dyn PropSource,
    jobs: impl IntoIterator<Item = (T, PathBuf)>,
    names: &[Arc<str>],
    cancel: &AtomicBool,
    mut on_result: impl FnMut(T, Result<Vec<PropCell>, ReadFail>),
) -> BatchEnd {
    let mut strikes = 0;
    for (tag, path) in jobs {
        if cancel.load(Ordering::Relaxed) {
            return BatchEnd::Cancelled;
        }
        let r = src.read(&path, names);
        if r == Err(ReadFail::Timeout) {
            strikes += 1;
            on_result(tag, r);
            if strikes >= STRIKES {
                return BatchEnd::Stalled;
            }
        } else {
            strikes = 0;
            on_result(tag, r);
        }
    }
    BatchEnd::Finished
}

// ------------------------------------------------------------------ the queue behind a list's rows

/// A file to read: where it is and the size and time it has now (the cache key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueJob {
    pub path: PathBuf,
    pub size: u64,
    pub modified_ms: i64,
}

/// What came of a queued job.
pub struct Done {
    pub job: QueueJob,
    pub names: Arc<[Arc<str>]>,
    pub result: Result<Vec<PropCell>, ReadFail>,
}

struct QueueState {
    jobs: VecDeque<QueueJob>,
    names: Arc<[Arc<str>]>,
    quit: bool,
    /// After a stall nothing is read until this time.
    paused_until: Option<Instant>,
    running: bool,
    /// The file being read now (a new request does not queue it a second time).
    current: Option<PathBuf>,
}

struct QueueShared {
    state: Mutex<QueueState>,
    wake: Condvar,
}

/// The files the visible rows of a list want, read one after another on a thread of its own. A new
/// request replaces what has not started yet (rows that scrolled away are not read); the file being
/// read is finished. The thread starts with the first job and ends when the queue is dropped.
pub struct ReadQueue {
    src: Arc<dyn PropSource>,
    sink: Arc<dyn Fn(Done) + Send + Sync>,
    shared: Arc<QueueShared>,
}

/// How long a stalled queue reads nothing.
pub const STALL_PAUSE: Duration = Duration::from_secs(10);

impl ReadQueue {
    /// `sink` gets every answer, on the queue's thread.
    pub fn new(src: Arc<dyn PropSource>, sink: impl Fn(Done) + Send + Sync + 'static) -> Self {
        let shared = Arc::new(QueueShared {
            state: Mutex::new(QueueState { jobs: VecDeque::new(), names: Arc::from(Vec::new()), quit: false, paused_until: None, running: false, current: None }),
            wake: Condvar::new(),
        });
        Self { src, sink: Arc::new(sink), shared }
    }

    /// Replaces the waiting jobs. Does nothing while the queue is paused after a stall.
    pub fn replace(&self, names: Arc<[Arc<str>]>, jobs: Vec<QueueJob>) {
        let mut st = self.shared.state.lock();
        if st.paused_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        st.paused_until = None;
        st.names = names;
        let current = st.current.clone();
        st.jobs = jobs.into_iter().filter(|j| Some(&j.path) != current.as_ref()).collect();
        let start = !st.running && !st.jobs.is_empty();
        if start {
            st.running = true;
        }
        drop(st);
        if start {
            let (src, sink, shared) = (self.src.clone(), self.sink.clone(), self.shared.clone());
            let spawned = std::thread::Builder::new().name("rf-propread".into()).spawn(move || run_queue(src, sink, shared));
            if spawned.is_err() {
                self.shared.state.lock().running = false;
            }
        } else {
            self.shared.wake.notify_one();
        }
    }

    /// Drops every waiting job.
    pub fn clear(&self) {
        self.shared.state.lock().jobs.clear();
    }

    /// Jobs waiting (the one being read is not counted).
    pub fn waiting(&self) -> usize {
        self.shared.state.lock().jobs.len()
    }

    /// Whether the queue is paused after a stall.
    pub fn paused(&self) -> bool {
        self.shared.state.lock().paused_until.is_some_and(|t| Instant::now() < t)
    }
}

impl Drop for ReadQueue {
    fn drop(&mut self) {
        let mut st = self.shared.state.lock();
        st.quit = true;
        st.jobs.clear();
        drop(st);
        self.shared.wake.notify_all();
    }
}

fn run_queue(src: Arc<dyn PropSource>, sink: Arc<dyn Fn(Done) + Send + Sync>, shared: Arc<QueueShared>) {
    let mut strikes = 0;
    loop {
        let (job, names) = {
            let mut st = shared.state.lock();
            loop {
                if st.quit {
                    st.running = false;
                    return;
                }
                if let Some(j) = st.jobs.pop_front() {
                    st.current = Some(j.path.clone());
                    break (j, st.names.clone());
                }
                // idle: wait for work, and leave for good when nobody asks for a minute
                if shared.wake.wait_for(&mut st, Duration::from_secs(60)).timed_out() && st.jobs.is_empty() {
                    st.running = false;
                    return;
                }
            }
        };
        let result = src.read(&job.path, &names);
        if result == Err(ReadFail::Timeout) {
            strikes += 1;
        } else {
            strikes = 0;
        }
        sink(Done { job, names, result });
        let mut st = shared.state.lock();
        st.current = None;
        if strikes >= STRIKES {
            strikes = 0;
            st.jobs.clear();
            st.paused_until = Some(Instant::now() + STALL_PAUSE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn names(items: &[&str]) -> Vec<Arc<str>> {
        items.iter().map(|s| Arc::from(*s)).collect()
    }

    fn cell(s: &str) -> PropCell {
        PropCell::new(s, PropValue::text(s))
    }

    #[test]
    fn a_vartype_decides_the_kind() {
        assert_eq!(kind_of_vartype(31), PropKind::Text); // LPWSTR
        assert_eq!(kind_of_vartype(19), PropKind::Number); // UI4
        assert_eq!(kind_of_vartype(21), PropKind::Number); // UI8
        assert_eq!(kind_of_vartype(5), PropKind::Number); // R8
        assert_eq!(kind_of_vartype(64), PropKind::DateTime);
        assert_eq!(kind_of_vartype(11), PropKind::Bool);
        assert_eq!(kind_of_vartype(0x1000 | 31), PropKind::Text, "a list of strings");
        assert_eq!(kind_of_vartype(0x1000 | 19), PropKind::Text, "a list of numbers is shown as text");
    }

    #[test]
    fn online_only_files_are_the_ones_a_read_would_download() {
        assert!(is_online_only(attrs::RECALL_ON_DATA_ACCESS));
        assert!(is_online_only(attrs::RECALL_ON_OPEN | attrs::ARCHIVE));
        assert!(is_online_only(attrs::OFFLINE));
        assert!(!is_online_only(attrs::ARCHIVE | attrs::HIDDEN));
        assert!(!is_online_only(0));
    }

    #[test]
    fn file_times_become_unix_milliseconds() {
        assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000), 0, "1970");
        assert_eq!(filetime_to_unix_ms(116_444_736_000_000_000 + 10_000_000), 1000);
        assert_eq!(filetime_to_unix_ms(0), 0);
    }

    #[test]
    fn a_batch_reads_in_order_and_stops_when_cancelled() {
        let src = FakeSource::new(|p, n| Ok(n.iter().map(|_| cell(&p.to_string_lossy())).collect()));
        let jobs: Vec<(usize, PathBuf)> = (0..5).map(|i| (i, PathBuf::from(format!("f{i}")))).collect();
        let cancel = AtomicBool::new(false);
        let mut got = Vec::new();
        let end = read_batch(&src, jobs.clone(), &names(&["a", "b"]), &cancel, |t, r| got.push((t, r.unwrap().len())));
        assert_eq!(end, BatchEnd::Finished);
        assert_eq!(got, vec![(0, 2), (1, 2), (2, 2), (3, 2), (4, 2)]);

        let mut seen = 0;
        let end = read_batch(&src, jobs, &names(&["a"]), &cancel, |t, _| {
            seen += 1;
            if t == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(end, BatchEnd::Cancelled);
        assert_eq!(seen, 2, "the file after the cancel was not read");
    }

    #[test]
    fn one_slow_file_does_not_stop_the_batch_but_three_in_a_row_do_on_a_fake_source() {
        let src = FakeSource::new(|p, _| if p.to_string_lossy().starts_with("slow") { Err(ReadFail::Timeout) } else { Ok(vec![cell("x")]) });
        let cancel = AtomicBool::new(false);
        let run = |files: &[&str]| {
            let mut fails = 0;
            let end = read_batch(&src, files.iter().enumerate().map(|(i, f)| (i, PathBuf::from(f))), &names(&["a"]), &cancel, |_, r| {
                fails += usize::from(r.is_err());
            });
            (end, fails)
        };
        assert_eq!(run(&["a", "slow1", "b", "slow2", "c", "slow3", "d"]), (BatchEnd::Finished, 3), "answers in between reset the count");
        assert_eq!(run(&["a", "slow1", "slow2", "slow3", "b", "c"]), (BatchEnd::Stalled, 3));
    }

    #[test]
    fn a_zero_date_is_no_value_and_the_attributes_decide_what_is_read() {
        assert_eq!(date_value(0), PropValue::Empty, "an empty FILETIME sorts with the files that have no date");
        assert_eq!(date_value(116_444_736_000_000_000 + 10_000_000), PropValue::Int(1000));
        assert_eq!(precheck(attrs::RECALL_ON_DATA_ACCESS), Err(ReadFail::OnlineOnly));
        assert_eq!(precheck(attrs::OFFLINE | attrs::ARCHIVE), Err(ReadFail::OnlineOnly));
        assert_eq!(precheck(attrs::DIRECTORY), Err(ReadFail::Unavailable));
        assert_eq!(precheck(attrs::ARCHIVE | attrs::HIDDEN), Ok(()));
        // a placeholder folder is still never opened
        assert_eq!(precheck(attrs::DIRECTORY | attrs::RECALL_ON_OPEN), Err(ReadFail::OnlineOnly));
    }

    #[test]
    fn a_folder_note_reads_in_utf16_and_in_the_ansi_code_page() {
        let text = "[.ShellClassInfo]\r\nInfoTip=\u{6e38}\u{620f}\u{5e93}\r\n";
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
        assert_eq!(rf_core::wintags::folder_note(&ini_text(&utf16, 936)).as_deref(), Some("\u{6e38}\u{620f}\u{5e93}"));
        // the same note as GBK bytes from a Chinese Windows machine (issue 2038)
        let mut gbk = b"[.ShellClassInfo]\r\nInfoTip=".to_vec();
        gbk.extend_from_slice(&[0xD3, 0xCE, 0xCF, 0xB7, 0xBF, 0xE2]);
        gbk.extend_from_slice(b"\r\n");
        assert_eq!(rf_core::wintags::folder_note(&ini_text(&gbk, 936)).as_deref(), Some("\u{6e38}\u{620f}\u{5e93}"));
    }

    #[test]
    fn work_in_front_of_a_job_on_the_shell_thread_is_not_charged_to_it() {
        // the shell thread is busy for 300 ms with something else (a menu, an icon)
        crate::sta::run(|_| std::thread::sleep(Duration::from_millis(300)));
        // the job itself takes no time: it must be answered although it waited longer than its run limit
        assert_eq!(call_timed(Duration::from_secs(10), Duration::from_millis(100), || 7), Some(7));
        // a job that really is slow once it has started is out of time
        assert_eq!(call_timed(Duration::from_secs(10), Duration::from_millis(50), || std::thread::sleep(Duration::from_millis(400))), None);
        assert_eq!(call_timed(Duration::from_secs(10), Duration::from_secs(10), || 1), Some(1), "the thread lives on");
    }

    #[test]
    fn a_job_that_never_got_its_turn_is_skipped_when_the_turn_comes() {
        let ran = Arc::new(AtomicBool::new(false));
        crate::sta::run(|_| std::thread::sleep(Duration::from_millis(300)));
        let r = ran.clone();
        assert_eq!(call_timed(Duration::from_millis(50), Duration::from_secs(10), move || r.store(true, Ordering::SeqCst)), None);
        // a later job goes behind the sleeping one and the abandoned one; when it is answered the abandoned one has had its turn
        assert_eq!(call_timed(Duration::from_secs(10), Duration::from_secs(10), || 1), Some(1));
        assert!(!ran.load(Ordering::SeqCst), "nobody was waiting for that file any more, so it was not read");
    }

    #[test]
    fn online_only_and_missing_files_are_reported_not_hidden() {
        let src = FakeSource::new(|p, _| match p.to_string_lossy().as_ref() {
            "cloud" => Err(ReadFail::OnlineOnly),
            "gone" => Err(ReadFail::Unavailable),
            _ => Ok(vec![cell("v")]),
        });
        let mut out = Vec::new();
        read_batch(&src, [("cloud", PathBuf::from("cloud")), ("gone", PathBuf::from("gone")), ("ok", PathBuf::from("ok"))], &names(&["a"]), &AtomicBool::new(false), |t, r| {
            out.push((t, r.map(|v| v.len())))
        });
        assert_eq!(out, vec![("cloud", Err(ReadFail::OnlineOnly)), ("gone", Err(ReadFail::Unavailable)), ("ok", Ok(1))]);
    }

    fn job(name: &str) -> QueueJob {
        QueueJob { path: PathBuf::from(name), size: 1, modified_ms: 1 }
    }

    #[test]
    fn a_new_request_replaces_the_rows_that_have_not_started() {
        let (gate_tx, gate_rx) = mpsc::channel::<()>();
        let gate_rx = Mutex::new(gate_rx);
        let first_started = Arc::new(AtomicBool::new(false));
        let fs = first_started.clone();
        let src = Arc::new(FakeSource::new(move |p, _| {
            if p.to_string_lossy() == "first" {
                fs.store(true, Ordering::SeqCst);
                let _ = gate_rx.lock().recv_timeout(Duration::from_secs(10));
            }
            Ok(vec![cell("v")])
        }));
        let (tx, rx) = mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let q = ReadQueue::new(src.clone(), move |d| {
            let _ = tx.lock().send(d.job.path.to_string_lossy().into_owned());
        });
        q.replace(Arc::from(names(&["a"])), vec![job("first"), job("old1"), job("old2")]);
        while !first_started.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
        // the rows scrolled away: the old ones are dropped, the new ones wait behind the file being read
        q.replace(Arc::from(names(&["a"])), vec![job("new1"), job("new2")]);
        assert_eq!(q.waiting(), 2);
        gate_tx.send(()).unwrap();
        let got: Vec<String> = (0..3).map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap()).collect();
        assert_eq!(got, vec!["first", "new1", "new2"]);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err(), "old1 and old2 were never read");
        assert_eq!(src.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_queue_that_stalls_pauses_and_nothing_is_read_while_it_does() {
        let src = Arc::new(FakeSource::new(|_, _| Err(ReadFail::Timeout)));
        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let q = ReadQueue::new(src.clone(), move |_| {
            let _ = tx.lock().send(());
        });
        q.replace(Arc::from(names(&["a"])), (0..10).map(|i| job(&format!("f{i}"))).collect());
        for _ in 0..STRIKES {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        // wait until the queue has noticed
        let t = Instant::now();
        while !q.paused() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(q.paused());
        assert_eq!(src.calls.load(Ordering::SeqCst), STRIKES, "the rest of the rows was not tried");
        q.replace(Arc::from(names(&["a"])), vec![job("again")]);
        assert_eq!(q.waiting(), 0, "a request during the pause is not queued");
    }

    #[test]
    fn dropping_the_queue_ends_its_thread() {
        let src = Arc::new(FakeSource::new(|_, _| Ok(vec![cell("v")])));
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let q = ReadQueue::new(src, move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        });
        q.replace(Arc::from(names(&["a"])), vec![job("x")]);
        let t = Instant::now();
        while count.load(Ordering::SeqCst) < 1 && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let shared = q.shared.clone();
        drop(q);
        let t = Instant::now();
        while shared.state.lock().running && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(!shared.state.lock().running);
    }

    /// Issue 6403: a WebP picture Windows cannot read gets its size from its own header, written as Windows writes a PNG's.
    #[test]
    fn a_blank_webp_size_is_filled_in_windows_own_words() {
        let data = |n: &str| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/look").join(n);
        let wanted = names(&[IMAGE_DIMENSIONS, IMAGE_WIDTH, IMAGE_HEIGHT, "System.Title"]);
        let blank = || vec![PropCell::empty(); 4];
        let (w, h) = image::image_dimensions(data("a.webp")).unwrap();
        let mut cells = blank();
        fill_missing_image_cells(&data("a.webp"), &wanted, &mut cells, Duration::from_secs(5));
        assert_eq!((&cells[1].value, &cells[2].value), (&PropValue::Int(i64::from(w)), &PropValue::Int(i64::from(h))));
        assert_eq!(cells[3], PropCell::empty());
        let png = SystemSource::new(Duration::from_secs(5)).read(&data("a.png"), &wanted).unwrap();
        let (pw, ph) = image::image_dimensions(data("a.png")).unwrap();
        let as_png = |t: &str| t.replacen(&w.to_string(), &pw.to_string(), 1).replacen(&h.to_string(), &ph.to_string(), 1);
        assert_eq!(png[0].text.to_string(), as_png(&cells[0].text));
        assert_eq!(png[1].text.to_string(), as_png(&cells[1].text));
        // what Windows gave stays, and other files are left alone
        let mut cells = vec![cell("x"), PropCell::empty(), PropCell::empty(), PropCell::empty()];
        fill_missing_image_cells(&data("a.webp"), &wanted, &mut cells, Duration::from_secs(5));
        assert_eq!(cells[0], cell("x"));
        let mut cells = blank();
        fill_missing_image_cells(&data("a.png"), &wanted, &mut cells, Duration::from_secs(5));
        assert_eq!(cells, blank());
    }

    #[test]
    fn video_dimensions_use_the_frame_size_without_changing_the_other_columns() {
        let path = Path::new("clip.MKV");
        let (asked, mut cells) = read_columns(path, names(&[IMAGE_DIMENSIONS]), |n| match &**n {
            FRAME_WIDTH => int_cell("1920 pixels".into(), 1920),
            FRAME_HEIGHT => int_cell("1080 pixels".into(), 1080),
            _ => PropCell::empty(),
        });
        assert!(!video_probe_wanted(&asked, &cells));
        fill_video_dimensions(&asked, &mut cells);
        assert_eq!(cells[0], cell("\u{202a}1920 x 1080\u{202c}"));

        let (asked, mut cells) = read_columns(path, names(&[FRAME_HEIGHT, IMAGE_DIMENSIONS]), |_| PropCell::empty());
        assert_eq!(asked, names(&[FRAME_HEIGHT, IMAGE_DIMENSIONS, FRAME_WIDTH]));
        let probe = MediaProbe { width: Some(1280), height: Some(720), ..Default::default() };
        fill_video_cells(&asked, &mut cells, &probe, 0);
        fill_video_dimensions(&asked, &mut cells);
        assert_eq!(cells[0].value, PropValue::Int(720));
        assert_eq!(cells[1], cell("\u{202a}1280 x 720\u{202c}"));

        let (asked, cells) = read_columns(path, names(&[IMAGE_DIMENSIONS]), |_| cell("native"));
        assert_eq!(asked.len(), 1);
        assert_eq!(cells[0], cell("native"));
        let (asked, _) = read_columns(Path::new("image.webp"), names(&[IMAGE_DIMENSIONS]), |_| PropCell::empty());
        assert_eq!(asked.len(), 1);
    }

    /// Issue 2852: a video whose handler is missing shows blank cells; the header fills them, in
    /// Windows' units so they sort as numbers, and a cell Windows answered is left alone.
    #[test]
    fn empty_video_cells_fill_from_the_header_probe() {
        let wanted = names(&[DURATION, FRAME_WIDTH, FRAME_HEIGHT, FRAME_RATE, TOTAL_BITRATE, "System.Title"]);
        let probe = MediaProbe { duration_100ns: Some(900_000_000), width: Some(1_920), height: Some(1_080), frame_rate_milli: Some(29_970) };
        // 90 seconds, 11_250_000 bytes: exactly 1_000_000 bits a second
        let mut cells = vec![PropCell::empty(), PropCell::empty(), PropCell::empty(), PropCell::empty(), PropCell::empty(), cell("Clip")];
        assert!(video_fallback_wanted(&wanted, &cells));
        assert!(video_probe_wanted(&wanted, &cells));
        fill_video_cells(&wanted, &mut cells, &probe, 11_250_000);
        assert_eq!(cells[0], PropCell::new("00:01:30", PropValue::Int(900_000_000)));
        assert_eq!(cells[1], PropCell::new("1920", PropValue::Int(1_920)));
        assert_eq!(cells[2], PropCell::new("1080", PropValue::Int(1_080)));
        assert_eq!(cells[3], PropCell::new("29.97", PropValue::Int(29_970)));
        assert_eq!(cells[4], PropCell::new("1000 kbps", PropValue::Int(1_000_000)));
        assert_eq!(cells[5], cell("Clip"), "not a video cell, not touched");

        // what Windows gave stays, even when the header disagrees
        let mut cells = vec![PropCell::new("00:00:10", PropValue::Int(100_000_000)), PropCell::empty()];
        fill_video_cells(&names(&[DURATION, FRAME_WIDTH]), &mut cells, &probe, 11_250_000);
        assert_eq!(cells[0].value, PropValue::Int(100_000_000));
        assert_eq!(cells[1].value, PropValue::Int(1_920));

        // nothing known: nothing invented
        let mut cells = vec![PropCell::empty(), PropCell::empty()];
        fill_video_cells(&names(&[FRAME_RATE, TOTAL_BITRATE]), &mut cells, &MediaProbe::default(), 11_250_000);
        assert!(cells.iter().all(|c| c.value.is_empty() && c.text.is_empty()));
        assert_eq!(frame_rate_text(30_000), "30");
        assert_eq!(frame_rate_text(23_976), "23.976");
        assert_eq!(total_bitrate_bps(0, 100_000_000), None);
        assert_eq!(total_bitrate_bps(1_000, 0), None);
    }

    #[test]
    fn a_blank_bitrate_needs_no_header_when_windows_gave_the_duration() {
        // ProRes in MOV: duration and size from Windows, frame rate and bitrate blank. The
        // bitrate divides out of size and duration; the rate still needs the header.
        let wanted = names(&[DURATION, FRAME_RATE, TOTAL_BITRATE]);
        let mut cells = vec![PropCell::new("00:00:10", PropValue::Int(100_000_000)), PropCell::empty(), PropCell::empty()];
        assert!(video_probe_wanted(&wanted, &cells), "the frame rate is still missing");
        let probe = MediaProbe { frame_rate_milli: Some(25_000), ..MediaProbe::default() };
        fill_video_cells(&wanted, &mut cells, &probe, 12_500_000);
        assert_eq!(cells[1], PropCell::new("25", PropValue::Int(25_000)));
        assert_eq!(cells[2], PropCell::new("10000 kbps", PropValue::Int(10_000_000)));

        // only the bitrate blank and the duration known: no header read at all
        let wanted = names(&[DURATION, TOTAL_BITRATE]);
        let cells = vec![PropCell::new("00:00:10", PropValue::Int(100_000_000)), PropCell::empty()];
        assert!(video_fallback_wanted(&wanted, &cells));
        assert!(!video_probe_wanted(&wanted, &cells));
        // and a read with no video column in it never probes
        assert!(!video_fallback_wanted(&names(&["System.Title"]), &[PropCell::empty()]));
        assert!(has_probe_ext(Path::new("clip.MKV")));
        assert!(!has_probe_ext(Path::new("clip.avi")));
    }

    /// The real property system on files made here: sizes and names are always there.
    #[test]
    fn the_system_source_reads_a_file_made_here_and_skips_a_folder() {
        let dir = std::env::temp_dir().join(format!("rf-propcols-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, vec![b'x'; 1536]).unwrap();
        let src = SystemSource::new(Duration::from_secs(20));
        let wanted = names(&["System.Size", "System.ItemTypeText", "System.Media.Duration", "No.Such.Property"]);
        let r = src.read(&file, &wanted);
        let folder = src.read(&dir, &wanted);
        let missing = src.read(&dir.join("nope.txt"), &wanted);
        let _ = std::fs::remove_dir_all(&dir);
        let cells = r.expect("the file is readable");
        assert_eq!(cells.len(), 4);
        assert_eq!(cells[0].value, PropValue::Int(1536), "the size is a number");
        assert!(!cells[0].text.is_empty(), "and has the text Explorer shows");
        assert!(!cells[1].text.is_empty());
        assert!(cells[2].value.is_empty(), "a text file has no duration");
        assert!(cells[3].value.is_empty(), "an unknown name is an empty cell, not an error");
        assert_eq!(folder, Err(ReadFail::Unavailable));
        assert_eq!(missing, Err(ReadFail::Unavailable));
    }


    #[test]
    fn a_link_target_fills_only_its_own_cell() {
        let wanted = names(&[LINK_TARGET, "System.Size"]);
        let cells = with_link_target(vec![PropCell::empty(), cell("x")], &wanted, Some(Path::new(r"C:\real")));
        assert_eq!(&*cells[0].text, r"C:\real");
        assert_eq!(cells[0].value, PropValue::text(r"C:\real"));
        assert_eq!(&*cells[1].text, "x", "the other cells keep the value the store gave");
        let cells = with_link_target(vec![cell("shortcut target"), cell("x")], &wanted, None);
        assert_eq!(&*cells[0].text, "shortcut target", "no reparse target leaves the store value alone");
    }

    /// The Link target column of a junction reads its stored target and keeps answering once
    /// the target folder is gone (issue 4784). A junction needs no rights to make.
    #[test]
    fn the_system_source_reads_the_target_of_a_junction() {
        let dir = std::env::temp_dir().join(format!("rf-link-target-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("joined"))
            .arg(dir.join("real"))
            .output()
            .is_ok_and(|o| o.status.success());
        if !made {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("mklink /J did not run here: skipped");
            return;
        }
        let src = SystemSource::new(Duration::from_secs(20));
        let wanted = names(&[LINK_TARGET, "System.Size"]);
        let cells = src.read(&dir.join("joined"), &wanted).expect("the junction answers");
        let plain = src.read(&dir.join("real"), &names(&[LINK_TARGET]));
        std::fs::remove_dir_all(dir.join("real")).unwrap();
        let broken = src.read(&dir.join("joined"), &wanted).expect("a broken junction still answers");
        let _ = std::fs::remove_dir(dir.join("joined"));
        let _ = std::fs::remove_dir_all(&dir);
        let want = dir.join("real").to_string_lossy().to_lowercase();
        for cells in [&cells, &broken] {
            assert_eq!(cells[0].text.trim_end_matches('\\').to_lowercase(), want, "the stored target is shown");
            assert!(cells[1].value.is_empty(), "a folder link has no size value");
        }
        assert_eq!(plain, Err(ReadFail::Unavailable), "a plain folder still has no link target");
    }

    /// A relative target that goes up is shown as the path it means, as Windows shows it, with no ".." left in it: the column sorts
    /// by this text (issue 4784). A symbolic link needs developer mode or administrator rights to make.
    #[test]
    fn a_relative_link_target_is_shown_without_dots() {
        let dir = std::env::temp_dir().join(format!("rf-link-dots-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("links")).unwrap();
        let (folder, file) = (dir.join("links").join("folder"), dir.join("links").join("file.txt"));
        // (neither target is there: the text comes from the link alone)
        let made = std::os::windows::fs::symlink_dir(r"..\real", &folder).is_ok() && std::os::windows::fs::symlink_file(r"..\real.txt", &file).is_ok();
        let src = SystemSource::new(Duration::from_secs(20));
        let read = made.then(|| [&folder, &file].map(|link| src.read(link, &names(&[LINK_TARGET]))));
        let _ = std::fs::remove_dir(&folder);
        let _ = std::fs::remove_dir_all(&dir);
        let Some([folder, file]) = read else {
            eprintln!("symbolic links cannot be made here: skipped");
            return;
        };
        assert_eq!(&*folder.expect("the folder link answers")[0].text, dir.join("real").to_string_lossy());
        assert_eq!(&*file.expect("the file link answers")[0].text, dir.join("real.txt").to_string_lossy());
    }

    #[test]
    fn the_system_lists_properties_with_display_names_and_describes_them_by_name() {
        let all = list_properties(Listing::Viewable);
        assert!(all.len() > 100, "{} properties", all.len());
        let dur = all.iter().find(|p| p.canonical == "System.Media.Duration").expect("duration is listed");
        assert!(!dur.display.is_empty());
        assert_eq!(dur.kind, PropKind::Number);
        let distinct: std::collections::HashSet<&str> = all.iter().map(|p| p.canonical.as_str()).collect();
        assert_eq!(distinct.len(), all.len(), "no property twice");
        let d = describe(&names(&["System.Photo.DateTaken", "No.Such.Property"]));
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].as_ref().map(|p| p.kind), Some(PropKind::DateTime));
        assert!(d[1].is_none());
    }
}
