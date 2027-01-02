//! Hosts Windows preview handlers (IPreviewHandler — what Explorer's preview pane uses for
//! Office documents, PDF, video/audio, fonts, …) in a borderless window owned by the app
//! window and kept over the preview pane.
//!
//! Everything runs on its own dedicated preview STA thread (`crate::sta::run_preview`), and
//! preview handlers are instantiated out-of-process (`CLSCTX_LOCAL_SERVER`, i.e. `prevhost.exe`)
//! first, while the host window stays unowned and hidden throughout `Unload` and `DoPreview`.
//! That prevents cross-thread Win32 deadlocks between the UI thread's window and the preview
//! host when opening or switching away from a previewed PDF (issue 471).

use std::cell::RefCell;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, STGM_READ, STGM_SHARE_DENY_NONE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{
    ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem, IPreviewHandler,
    IPreviewHandlerVisuals, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, RegisterClassW, SW_HIDE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindowAsync, WINDOW_EX_STYLE, WNDCLASSW, WS_CLIPCHILDREN,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{GUID, Interface, PCWSTR, w};

use crate::wide::wide;

const PREVIEW_HANDLER_IID: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// Outcome of resolving a Windows preview handler for a file type (issue 2280).
///
/// Only clearly broken registrations return [`Self::EmptyKey`] or [`Self::Unregistered`]:
/// a file type with no preview-handler key at all returns [`Self::None`], which is normal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerLookup {
    /// A valid preview-handler CLSID was resolved and has a registered COM server.
    Found(GUID),
    /// No preview handler is registered for this file type (or it was disabled after hanging).
    None,
    /// A `shellex\{8895b1c6-b41f-4c1c-a562-0d564250836f}` key exists along the extension's
    /// association route, but its default value is empty or unset.
    EmptyKey { ext: String },
    /// A preview-handler entry exists, but its value is a malformed CLSID string or names a
    /// CLSID with no `CLSID`, `WOW6432Node\CLSID` or `PackagedCom\ClassIndex` key at all.
    Unregistered { ext: String, clsid: String },
}

/// Read-only registry/association view for [`lookup_handler_with`], so unit tests can
/// exercise every decision branch against a fake registry without reading the real one
/// (issue 2280).
trait HandlerReg {
    /// Whether `subkey` exists under `HKEY_CLASSES_ROOT`.
    fn hkcr_exists(&self, subkey: &str) -> bool;
    /// Default (`""`) string value of `subkey` under `HKEY_CLASSES_ROOT`, if present.
    fn hkcr_default(&self, subkey: &str) -> Option<String>;
    /// Named string value `name` of `subkey` under `HKEY_CLASSES_ROOT`, if present.
    fn hkcr_value(&self, subkey: &str, name: &str) -> Option<String>;
    /// Effective ProgID resolved by Windows shell associations (includes UserChoice).
    fn user_progid(&self, _dotted_ext: &str) -> Option<String> {
        None
    }
    /// Preview-handler CLSID string returned by `AssocQueryStringW`, if any.
    fn assoc_handler(&self, _dotted_ext: &str) -> Option<String> {
        None
    }
}

struct WinReg;

impl HandlerReg for WinReg {
    fn hkcr_exists(&self, subkey: &str) -> bool {
        use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW};
        let w = wide(subkey);
        let mut h = HKEY::default();
        let ok = unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, PCWSTR(w.as_ptr()), None, KEY_READ, &mut h) }.is_ok();
        if ok {
            unsafe {
                let _ = RegCloseKey(h);
            }
        }
        ok
    }

    fn hkcr_default(&self, subkey: &str) -> Option<String> {
        hkcr_reg_string(subkey, None)
    }

    fn hkcr_value(&self, subkey: &str, name: &str) -> Option<String> {
        hkcr_reg_string(subkey, Some(name))
    }

    fn user_progid(&self, dotted_ext: &str) -> Option<String> {
        use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_PROGID};
        let ext = wide(dotted_ext);
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_IGNOREUNKNOWN,
                ASSOCSTR_PROGID,
                PCWSTR(ext.as_ptr()),
                PCWSTR::null(),
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
            .ok()
            .ok()?;
        }
        let s = crate::wide::from_wide(&buf);
        (!s.is_empty()).then_some(s)
    }

    fn assoc_handler(&self, dotted_ext: &str) -> Option<String> {
        let ext = wide(dotted_ext);
        let iid = wide(PREVIEW_HANDLER_IID);
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_DEFAULTTOSTAR,
                ASSOCSTR_SHELLEXTENSION,
                PCWSTR(ext.as_ptr()),
                PCWSTR(iid.as_ptr()),
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
            .ok()
            .ok()?;
        }
        Some(crate::wide::from_wide(&buf))
    }
}

fn hkcr_reg_string(subkey: &str, name: Option<&str>) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    let k = wide(subkey);
    let v = name.map(wide);
    let val_ptr = v.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    let mut buf = [0u16; 260];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            PCWSTR(k.as_ptr()),
            val_ptr,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let n = (len as usize / 2).min(buf.len());
    let s = String::from_utf16_lossy(&buf[..n]);
    Some(s.trim_end_matches('\0').to_string())
}

/// Parses a CLSID string with matching `{...}` braces or bare UUID form.
/// Malformed strings (including half-braced strings) return `None` and are
/// reported as [`HandlerLookup::Unregistered`] (issue 2280).
fn parse_clsid(raw: &str) -> Option<GUID> {
    let s = raw.trim();
    let inner = match (s.strip_prefix('{'), s.ends_with('}')) {
        (Some(rest), true) => rest.strip_suffix('}')?,
        (None, false) => s,
        _ => return None,
    };
    GUID::try_from(inner).ok()
}

fn format_clsid(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

fn is_clsid_registered(braced_clsid: &str, reg: &impl HandlerReg) -> bool {
    // Check both native and 32-bit WOW6432Node views: 32-bit preview handlers run
    // out-of-process via 32-bit prevhost.exe (`CLSCTX_LOCAL_SERVER`).
    for base in ["CLSID", "WOW6432Node\\CLSID"] {
        if reg.hkcr_exists(&format!("{base}\\{braced_clsid}\\InprocServer32"))
            || reg.hkcr_exists(&format!("{base}\\{braced_clsid}\\LocalServer32"))
        {
            return true;
        }
    }
    // Only a CLSID with no key at all counts as unregistered (#2280: report only clearly broken
    // registrations): a bare CLSID key or a packaged (MSIX) COM class may still be served by
    // routes this check doesn't follow.
    ["CLSID", "WOW6432Node\\CLSID", "PackagedCom\\ClassIndex"].iter().any(|base| reg.hkcr_exists(&format!("{base}\\{braced_clsid}")))
}

fn validate_clsid(ext: String, raw: &str, reg: &impl HandlerReg) -> HandlerLookup {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HandlerLookup::EmptyKey { ext };
    }
    let Some(guid) = parse_clsid(trimmed) else {
        return HandlerLookup::Unregistered { ext, clsid: trimmed.to_string() };
    };
    let braced = format_clsid(&guid);
    if is_clsid_registered(&braced, reg) {
        HandlerLookup::Found(guid)
    } else {
        HandlerLookup::Unregistered { ext, clsid: braced }
    }
}

fn lookup_handler_with(ext: &str, reg: &impl HandlerReg) -> HandlerLookup {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    if ext.is_empty() {
        return HandlerLookup::None;
    }
    let dotted = format!(".{ext}");
    if let Some(raw) = reg.assoc_handler(&dotted) {
        return validate_clsid(ext, &raw, reg);
    }
    // Walk the extension's association routes in Windows' precedence order to distinguish
    // "no preview handler configured" (`None`) from a clearly broken entry (`EmptyKey` /
    // `Unregistered`) (issue 2280).
    let mut roots: Vec<String> = Vec::with_capacity(4);
    let mut push_root = |r: String| {
        let r = r.trim().to_string();
        if !r.is_empty() && !roots.iter().any(|x| x.eq_ignore_ascii_case(&r)) {
            roots.push(r);
        }
    };
    push_root(dotted.clone());
    if let Some(progid) = reg.user_progid(&dotted).or_else(|| reg.hkcr_default(&dotted)) {
        push_root(progid);
    }
    push_root(format!("SystemFileAssociations\\{dotted}"));
    if let Some(perceived) = reg.hkcr_value(&dotted, "PerceivedType") {
        let perceived = perceived.trim();
        if !perceived.is_empty() {
            push_root(format!("SystemFileAssociations\\{perceived}"));
        }
    }
    for root in roots {
        let shellex = format!("{root}\\shellex\\{PREVIEW_HANDLER_IID}");
        if reg.hkcr_exists(&shellex) {
            return match reg.hkcr_default(&shellex) {
                // This walk only tells a broken entry from no handler. Whether a handler is used
                // stays with AssocQueryString above, as before #2444: a valid CLSID reached only
                // here (e.g. Windows Media Player's handler on a ProgID that the association
                // query skips) would replace our own media player for .avi, .wmv, .aac...
                Some(raw) => match validate_clsid(ext, &raw, reg) {
                    HandlerLookup::Found(_) => HandlerLookup::None,
                    broken => broken,
                },
                None => HandlerLookup::EmptyKey { ext },
            };
        }
    }
    HandlerLookup::None
}

/// Resolves the preview handler for `path`'s type and reports clearly broken registrations
/// (empty `shellex` key or unregistered/malformed CLSID) (issue 2280).
pub fn lookup_handler(path: &Path) -> HandlerLookup {
    if stopped_answering(path) {
        return HandlerLookup::None;
    }
    let Some(ext) = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).filter(|e| !e.is_empty()) else {
        return HandlerLookup::None;
    };
    page_not_source(&ext, lookup_handler_with(&ext, &WinReg), &WinReg)
}

/// PowerToys' code editor, which takes over `.html` and shows its source.
const POWERTOYS_EDITOR: &str = "{D8034CFA-F34B-41FE-AD45-62FCBB52A6DA}";
/// The handler every Windows has for `.html` and `.htm`, which draws the page.
const WINDOWS_HTML: &str = "{F8B8412B-DEA3-4130-B36C-5E8BE73106AC}";

/// HTML is asked for only to see the page (setting `preview_html_page`; its source is drawn by rustyfiles itself): with PowerToys in
/// front, the handler of Windows that it covers is used (issue 6544).
fn page_not_source(ext: &str, found: HandlerLookup, reg: &impl HandlerReg) -> HandlerLookup {
    let covered = matches!(ext, "html" | "htm")
        && matches!(&found, HandlerLookup::Found(g) if Some(*g) == parse_clsid(POWERTOYS_EDITOR))
        && is_clsid_registered(WINDOWS_HTML, reg);
    match parse_clsid(WINDOWS_HTML).filter(|_| covered) {
        Some(windows) => HandlerLookup::Found(windows),
        None => found,
    }
}

/// Whether Windows marked `path` as downloaded from the internet (its `Zone.Identifier` stream names the Internet or the Restricted
/// zone): the files Office opens in Protected View. Reads a small stream beside the file: not on the interface's thread.
///
/// WHY: Word's, Excel's and PowerPoint's preview handlers refuse such a file (Word answers the file with E_NOTIMPL and its
/// DoPreview with E_FAIL; Excel and PowerPoint load nothing either), after starting Word or Excel for it (Excel takes ~9 s). The
/// pane then stayed empty without a word, and an e-mail attachment or a download never showed (Word 16.0.20625, Windows 11 26300).
pub fn from_the_internet(path: &Path) -> bool {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::read(&stream).ok().and_then(|b| zone_of(&String::from_utf8_lossy(&b))).is_some_and(|zone| zone >= 3)
}

/// The zone a `Zone.Identifier` stream names (`ZoneId=3` under `[ZoneTransfer]`: 3 the Internet, 4 Restricted sites; 0–2 this
/// computer, the intranet and trusted sites).
pub fn zone_of(text: &str) -> Option<u32> {
    text.lines().find_map(|l| l.trim().trim_start_matches('\u{feff}').strip_prefix("ZoneId=")?.trim().parse().ok())
}

/// CLSID of the preview handler registered for `path`'s type, if any.
pub fn handler_for(path: &Path) -> Option<GUID> {
    match lookup_handler(path) {
        HandlerLookup::Found(clsid) => Some(clsid),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Media,
    Handler,
}

struct Host {
    hwnd: HWND,
    kind: HostKind,
    owner: isize,
    path: Option<PathBuf>,
    handler: Option<IPreviewHandler>,
    /// Our own media player (Media Foundation's MFPlay) for audio / video that have no preview handler.
    player: Option<Player>,
}

struct Player {
    path: PathBuf,
    mp: windows::Win32::Media::MediaFoundation::IMFPMediaPlayer,
    /// Play was asked for before the file finished opening: the timer starts it.
    pending_play: u32,
    /// The last play / pause asked for, and when. MFPlay applies both asynchronously: its own
    /// state still says the old thing for a moment, and a second press decided from it would
    /// repeat the first command instead of undoing it.
    asked: Option<(bool, std::time::Instant)>,
    /// Where the first play starts, in seconds (the file was left at this point earlier: `media_play_from`).
    start_at: Option<f64>,
    /// Hears when MFPlay gives the file up (see [`PlayerEvents`]).
    _events: windows::Win32::Media::MediaFoundation::IMFPMediaPlayerCallback,
}

const PLAY_TIMER: usize = 1;
/// For this long after a play / pause, what was asked answers "is it playing" (see `Player::asked`).
const ASKED_HOLDS: std::time::Duration = std::time::Duration::from_millis(500);

/// What the video's own window tells the app: clicks on the picture land on that window, never
/// on the app's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    /// Playback was started or paused (by the app or by a click on the picture).
    Playing(bool),
    /// The picture was double-clicked.
    DoubleClick,
    /// Windows cannot play this file (named, for the word may come when the next one is already asked for).
    Failed(PathBuf),
}

static MEDIA_EVENTS: std::sync::Mutex<Option<Box<dyn Fn(MediaEvent) + Send>>> = std::sync::Mutex::new(None);

/// Sends the player's events to `f` (called on the shell STA thread; the newest caller wins).
pub fn set_media_events(f: impl Fn(MediaEvent) + Send + 'static) {
    *MEDIA_EVENTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
}

fn emit(e: MediaEvent) {
    if let Some(f) = MEDIA_EVENTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        f(e);
    }
}

/// What MFPlay says about the file `path`. Only its giving up is of use; the rest is asked for (`media_state`).
///
/// WHY: MFPlay opens a file it has no decoder for (H.264 in 4:2:2 or 10 bit, what cameras record), tells its length, and only says
/// no when it is to play, a third of a second in. Nobody listened: DirectLook stayed black until its wait for the file ran out.
#[windows::core::implement(windows::Win32::Media::MediaFoundation::IMFPMediaPlayerCallback, Agile = false)]
struct PlayerEvents {
    path: PathBuf,
}

impl windows::Win32::Media::MediaFoundation::IMFPMediaPlayerCallback_Impl for PlayerEvents_Impl {
    fn OnMediaPlayerEvent(&self, header: *const windows::Win32::Media::MediaFoundation::MFP_EVENT_HEADER) {
        use windows::Win32::Media::MediaFoundation::{MFP_EVENT_TYPE_ERROR, MFP_MEDIAPLAYER_STATE_EMPTY};
        // SAFETY: MFPlay's own header, valid for the length of the call
        let Some(h) = (unsafe { header.as_ref() }) else { return };
        // (empty: the file was let go of; an error that leaves it open is not the end of it)
        if h.eEventType == MFP_EVENT_TYPE_ERROR && h.eState == MFP_MEDIAPLAYER_STATE_EMPTY {
            log::info!("media player: Windows does not play {} ({:?})", self.path.display(), h.hrEvent);
            emit(MediaEvent::Failed(self.path.clone()));
        }
    }
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_PAINT, WM_SIZE, WM_TIMER};
    // the player, if any (never while HOST is borrowed: messages can arrive re-entrantly)
    let player = || HOST.with(|h| h.try_borrow().ok().and_then(|h| h.as_ref().and_then(|x| x.player.as_ref().map(|p| p.mp.clone()))));
    match msg {
        WM_TIMER if wp.0 == PLAY_TIMER => {
            // start playback once the file is open (MFPlay opens it asynchronously)
            let Some(mp) = player() else {
                unsafe {
                    let _ = KillTimer(Some(hwnd), PLAY_TIMER);
                }
                return LRESULT(0);
            };
            // paused meanwhile (a timer message already queued outlives KillTimer): nothing to start
            let wanted = HOST.with(|h| h.try_borrow().ok().and_then(|h| h.as_ref().and_then(|x| x.player.as_ref().map(|p| p.pending_play > 0)))).unwrap_or(true);
            if !wanted {
                unsafe {
                    let _ = KillTimer(Some(hwnd), PLAY_TIMER);
                }
                return LRESULT(0);
            }
            let ready = unsafe { mp.GetMediaItem() }.is_ok();
            let started = ready && {
                apply_sound(&mp);
                // (the place it was left at, once: the position can only be set when the file is open)
                let from = HOST.with(|h| h.try_borrow_mut().ok().and_then(|mut h| h.as_mut()?.player.as_mut()?.start_at.take()));
                if let Some(secs) = from {
                    use windows::Win32::Media::MediaFoundation::MFP_POSITIONTYPE_100NS;
                    let at = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from((secs.max(0.0) * 1e7) as i64);
                    unsafe {
                        let _ = mp.SetPosition(&MFP_POSITIONTYPE_100NS, &at);
                    }
                }
                unsafe { mp.Play() }.is_ok() && {
                    let _ = unsafe { mp.UpdateVideo() };
                    true
                }
            };
            let give_up = HOST.with(|h| {
                h.try_borrow_mut().ok().and_then(|mut h| {
                    let p = h.as_mut()?.player.as_mut()?;
                    p.pending_play = p.pending_play.saturating_sub(1);
                    Some(p.pending_play == 0)
                })
            });
            if give_up == Some(true) && !started {
                // issue 3378: the file never opened in time, so Play was never reached.
                log::info!("media player: gave up waiting for the media item to open (black preview)");
            }
            if started || give_up != Some(false) {
                HOST.with(|h| {
                    if let Ok(mut h) = h.try_borrow_mut() {
                        if let Some(p) = h.as_mut().and_then(|x| x.player.as_mut()) {
                            p.pending_play = 0;
                        }
                    }
                });
                unsafe {
                    let _ = KillTimer(Some(hwnd), PLAY_TIMER);
                }
            }
            LRESULT(0)
        }
        WM_SIZE | WM_PAINT => {
            if let Some(mp) = player() {
                unsafe {
                    let _ = mp.UpdateVideo();
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // clicking the video toggles play / pause, like most players; a double click (two
        // clicks: paused and resumed, or the other way round) is the app's to answer (fullscreen)
        WM_LBUTTONUP => {
            media_toggle();
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            emit(MediaEvent::DoubleClick);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Automated UI tests set this: a test must never make a sound.
fn muted_for_tests() -> bool {
    std::env::var_os("RUSTYFILES_MUTE").is_some()
}

/// The volume (0..1, as f32 bits) and mute the look window asked for: kept here so a file that is still opening gets
/// them when it starts (a heavy clip played by Windows had no volume control at all, Discord "volume slider" thread).
static SOUND_VOLUME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0x3f80_0000);
static SOUND_MUTE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The volume to give MFPlay for `volume` (0..1) and `muted`; a test run stays silent whatever was asked.
fn sound_level(volume: f32, muted: bool, tests: bool) -> (f32, bool) {
    (if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 }, muted || tests)
}

fn apply_sound(mp: &windows::Win32::Media::MediaFoundation::IMFPMediaPlayer) {
    use std::sync::atomic::Ordering::Relaxed;
    let (v, m) = sound_level(f32::from_bits(SOUND_VOLUME.load(Relaxed)), SOUND_MUTE.load(Relaxed), muted_for_tests());
    unsafe {
        let _ = mp.SetVolume(v);
        let _ = mp.SetMute(m);
    }
}

/// Sets the volume (0..1) and mute of the video Windows plays, now and for the file that opens next. STA thread.
pub fn media_set_sound(volume: f32, muted: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    SOUND_VOLUME.store(volume.to_bits(), Relaxed);
    SOUND_MUTE.store(muted, Relaxed);
    if let Some(mp) = current_player() {
        apply_sound(&mp);
    }
}

#[cfg(test)]
mod sound_tests {
    #[test]
    fn level_is_clamped_and_tests_stay_silent() {
        assert_eq!(super::sound_level(0.5, false, false), (0.5, false));
        assert_eq!(super::sound_level(1.7, false, false), (1.0, false));
        assert_eq!(super::sound_level(-1.0, true, false), (0.0, true));
        assert_eq!(super::sound_level(f32::NAN, false, false), (1.0, false));
        assert_eq!(super::sound_level(0.5, false, true), (0.5, true));
    }
}

/// Whether `path` is audio / video our own player tries (Media Foundation decides in the end).
pub fn is_playable(path: &Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(
        ext.as_str(),
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "mpg" | "mpeg" | "ts" | "m2ts" | "mts" | "3gp" | "lrf" | "mp3" | "wav" | "m4a" | "aac" | "flac" | "wma" | "ogg" | "opus"
    )
}

/// Whether our Media Foundation player plays `codec` ("hevc", "h264", "vp9"; FilmCraft's codec
/// names): Windows has a decoder (hardware or software) for it. HEVC comes from a Store extension
/// that may be missing; an unknown codec answers false.
///
/// WHY (issue 4334): AV1 answers false even where its Store extension is installed. MFPlay opens such
/// a file, then its Play fails with E_NOTIMPL and the player is empty again, so DirectLook called a
/// video FilmCraft decodes unsupported.
pub fn mf_decodes(codec: &str) -> bool {
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
        MFVideoFormat_HEVC, MFVideoFormat_VP90,
    };
    let c = codec.to_ascii_lowercase();
    let (bucket, sub) = if c.contains("hevc") || c.contains("265") {
        (0usize, MFVideoFormat_HEVC)
    } else if c.contains("h264") || c.contains("avc") || c.contains("264") {
        (1, MFVideoFormat_H264)
    } else if c.contains("vp9") || c.contains("vp09") {
        (2, MFVideoFormat_VP90)
    } else {
        return false;
    };
    // Three buckets, and the answer only changes when a codec extension is installed or removed: kept for a
    // few minutes instead of enumerating decoders at every heavy-video open.
    static KEPT: std::sync::Mutex<[Option<(std::time::Instant, bool)>; 3]> = std::sync::Mutex::new([None; 3]);
    if let Ok(kept) = KEPT.lock() {
        if let Some((at, answer)) = kept[bucket] {
            if at.elapsed() < std::time::Duration::from_secs(300) {
                return answer;
            }
        }
    }
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: sub };
    // DirectLook may ask from a worker thread that has no apartment yet (already in one is fine)
    let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
    unsafe {
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
        let answer = if MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), None, &mut list, &mut n).is_err() || list.is_null() {
            false
        } else {
            for i in 0..n as usize {
                drop(std::ptr::read(list.add(i)));
            }
            windows::Win32::System::Com::CoTaskMemFree(Some(list as *const _));
            n > 0
        };
        // (a "no" is not kept: a codec installed a moment ago has to work at the next open)
        if answer && let Ok(mut kept) = KEPT.lock() {
            kept[bucket] = Some((std::time::Instant::now(), answer));
        }
        answer
    }
}

type MfpCreate = unsafe extern "system" fn(
    windows::core::PCWSTR,
    windows_core::BOOL,
    windows::Win32::Media::MediaFoundation::MFP_CREATION_OPTIONS,
    *mut core::ffi::c_void,
    HWND,
    *mut *mut core::ffi::c_void,
) -> windows_core::HRESULT;

/// Media Foundation is loaded on the first Play, not at start-up: linking MFPCreateMediaPlayer
/// statically made every launch load mfplay.dll and mfplat.dll. Also runs MFStartup once.
fn mf_create() -> Option<MfpCreate> {
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    use windows::core::s;
    static F: std::sync::OnceLock<Option<MfpCreate>> = std::sync::OnceLock::new();
    *F.get_or_init(|| unsafe {
        let plat = crate::load_system_dll(w!("mfplat.dll")).ok()?;
        if let Some(startup) = GetProcAddress(plat, s!("MFStartup")) {
            // SAFETY: MFStartup(ULONG Version, DWORD dwFlags) -> HRESULT
            let startup: unsafe extern "system" fn(u32, u32) -> windows_core::HRESULT = std::mem::transmute(startup);
            let _ = startup(windows::Win32::Media::MediaFoundation::MF_VERSION, windows::Win32::Media::MediaFoundation::MFSTARTUP_FULL);
        }
        let play = crate::load_system_dll(w!("mfplay.dll")).ok()?;
        let f = GetProcAddress(play, s!("MFPCreateMediaPlayer"))?;
        // SAFETY: the documented signature (see MfpCreate)
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, MfpCreate>(f))
    })
}

/// Gives the player `path` as a source read from a byte stream of the file, which does take the `\\?\` form.
fn give_stream(mp: &windows::Win32::Media::MediaFoundation::IMFPMediaPlayer, path: &Path) -> windows_core::Result<()> {
    use windows::Win32::Media::MediaFoundation::*;
    let (long, name) = (crate::wide::long_path(path), wide(path));
    // SAFETY: both strings end in a zero; the objects live as long as the player needs them
    unsafe {
        let stream = MFCreateFile(MF_ACCESSMODE_READ, MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_FILEFLAGS_NONE, PCWSTR(long.as_ptr()))?;
        let (mut kind, mut source) = (MF_OBJECT_INVALID, None);
        // (of the name only the ending is used, to tell the kind of file)
        MFCreateSourceResolver()?.CreateObjectFromByteStream(&stream, PCWSTR(name.as_ptr()), MF_RESOLUTION_MEDIASOURCE.0 as u32, None, &mut kind, &mut source)?;
        let mut item = None;
        mp.CreateMediaItemFromObject(source.as_ref(), true, 0, Some(&mut item))?;
        mp.SetMediaItem(item.as_ref())
    }
}

/// Plays `path` with our own player; `rect` (screen pixels) shows its video over the pane,
/// `None` plays without a visible window (audio). Re-pressing play on the same file resumes.
/// Call on the shell STA thread.
pub fn media_play(owner: isize, path: &Path, rect: Option<RECT>) {
    media_play_from(owner, path, rect, None)
}

/// [`media_play`] that starts a file that is not open yet at `start` seconds instead of at its beginning (the preview pane's "go
/// on where it was left"). A file that is already open goes on from where it is, whatever `start` says.
pub fn media_play_from(owner: isize, path: &Path, rect: Option<RECT>, start: Option<f64>) {
    use windows::Win32::Media::MediaFoundation::{IMFPMediaPlayer, IMFPMediaPlayerCallback, MFP_OPTION_NO_REMOTE_DESKTOP_OPTIMIZATION};
    use windows::Win32::UI::WindowsAndMessaging::SetTimer;
    use windows_core::Interface;
    let Some(hwnd) = ensure_host_window(HostKind::Media) else { return };
    let same = HOST.with(|h| h.borrow().as_ref().is_some_and(|x| x.player.as_ref().is_some_and(|p| p.path == path)));
    if !same {
        stop_player();
        let Some(create) = mf_create() else {
            log::info!("media player: Media Foundation unavailable");
            emit(MediaEvent::Failed(path.to_path_buf()));
            return;
        };
        // (past 260 characters MFPlay takes no path, with `\\?\` or without: the player is made empty and given the file after)
        let long = path.as_os_str().encode_wide().count() >= 260;
        let w = wide(path);
        let url = if long { PCWSTR::null() } else { PCWSTR(w.as_ptr()) };
        let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
        let events: IMFPMediaPlayerCallback = PlayerEvents { path: path.to_path_buf() }.into();
        // SAFETY: the documented MFPCreateMediaPlayer signature; `raw` receives an owned reference, `events` lives as long as the
        // player (`Player::_events`). Without the free-threaded option MFPlay calls it on this thread, from its message loop.
        // WHY (issue 3378): MFPlay's remote-desktop optimization redirects video straight to the RDP
        // client. In an RDP session it only initializes once per process: after the first player is
        // Shutdown, every player re-created on this host renders black and never starts (the
        // timeline stays put). Opting out keeps MFPlay rendering into our own window on every play.
        // The flag is a no-op outside Remote Desktop Services.
        let hr = unsafe { create(url, windows_core::BOOL(0), MFP_OPTION_NO_REMOTE_DESKTOP_OPTIMIZATION, events.as_raw(), hwnd, &mut raw) };
        if hr.is_err() || raw.is_null() {
            log::info!("media player: can't open {} ({hr:?})", path.display());
            emit(MediaEvent::Failed(path.to_path_buf()));
            return;
        }
        // SAFETY: a non-null IMFPMediaPlayer pointer whose reference we now own
        let mp = unsafe { IMFPMediaPlayer::from_raw(raw) };
        if long && let Err(e) = give_stream(&mp, path) {
            log::info!("media player: can't open {} ({e:?})", path.display());
            // SAFETY: the player made above, not kept anywhere else
            let _ = unsafe { mp.Shutdown() };
            emit(MediaEvent::Failed(path.to_path_buf()));
            return;
        }
        HOST.with(|h| {
            if let Some(x) = h.borrow_mut().as_mut() {
                x.player = Some(Player { path: path.to_path_buf(), mp, pending_play: 0, asked: None, start_at: start, _events: events });
            }
        });
    }
    match rect {
        Some(r) if owner_can_show(owner) => {
            HOST.with(|h| {
                if let Some(x) = h.borrow_mut().as_mut() {
                    x.owner = owner;
                }
            });
            attach_and_position(hwnd, owner, r);
        }
        _ => {
            HOST.with(|h| {
                if let Some(x) = h.borrow_mut().as_mut() {
                    x.owner = 0;
                }
            });
            unsafe { detach_window(hwnd) };
        }
    }
    // ~6 s for the file to open; the timer plays it as soon as it can
    HOST.with(|h| {
        if let Some(p) = h.borrow_mut().as_mut().and_then(|x| x.player.as_mut()) {
            p.pending_play = 200;
            p.asked = Some((true, std::time::Instant::now()));
        }
    });
    unsafe {
        let _ = SetTimer(Some(hwnd), PLAY_TIMER, 30, None);
    }
}

fn current_player() -> Option<windows::Win32::Media::MediaFoundation::IMFPMediaPlayer> {
    HOST.with(|h| h.try_borrow().ok().and_then(|h| h.as_ref().and_then(|x| x.player.as_ref().map(|p| p.mp.clone()))))
}

/// Whether the player plays, as far as the user is concerned: a play still waiting for the file
/// to open counts, and for a moment after a play / pause what was asked does (see `Player::asked`).
fn playing_now(mp: &windows::Win32::Media::MediaFoundation::IMFPMediaPlayer) -> bool {
    use windows::Win32::Media::MediaFoundation::MFP_MEDIAPLAYER_STATE_PLAYING;
    let (pending, asked) =
        HOST.with(|h| h.try_borrow().ok().and_then(|h| h.as_ref().and_then(|x| x.player.as_ref().map(|p| (p.pending_play > 0, p.asked))))).unwrap_or((false, None));
    match asked {
        Some((want, at)) if at.elapsed() < ASKED_HOLDS => want,
        _ => pending || unsafe { mp.GetState() }.is_ok_and(|s| s == MFP_MEDIAPLAYER_STATE_PLAYING),
    }
}

/// Plays (`Some(true)`), pauses (`Some(false)`) or toggles (`None`) and returns whether the
/// player now plays; `None` without a player. The one place play / pause is decided, on the
/// thread that owns the player: the app's button and a click on the picture both end here, so
/// neither works from a stale copy of the state. The video window is left as it is.
fn set_playing(want: Option<bool>) -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    let mp = current_player()?;
    let play = want.unwrap_or_else(|| !playing_now(&mp));
    let ready = unsafe { mp.GetMediaItem() }.is_ok();
    // (never call the player while HOST is borrowed: its calls can re-enter the window procedure)
    let hwnd = HOST.with(|h| {
        let mut h = h.try_borrow_mut().ok()?;
        let x = h.as_mut()?;
        let p = x.player.as_mut()?;
        p.asked = Some((play, std::time::Instant::now()));
        // a pause also calls off a play still waiting for the file to open (the timer would
        // start it a moment later and the pause would be lost); a play before the file is open
        // waits for it the same way the first one does
        p.pending_play = if play && !ready { 200 } else { 0 };
        Some(x.hwnd)
    })?;
    unsafe {
        if play && ready {
            apply_sound(&mp);
            let _ = mp.Play();
            let _ = mp.UpdateVideo();
        } else if play {
            let _ = SetTimer(Some(hwnd), PLAY_TIMER, 30, None);
        } else {
            let _ = KillTimer(Some(hwnd), PLAY_TIMER);
            let _ = mp.Pause();
        }
    }
    emit(MediaEvent::Playing(play));
    Some(play)
}

/// Pauses our player. STA thread.
pub fn media_pause() {
    set_playing(Some(false));
}

/// Plays if paused, pauses if playing; returns whether it now plays. STA thread.
pub fn media_toggle() -> Option<bool> {
    set_playing(None)
}

/// Jumps to `fraction` (0..1) of the length. STA thread.
pub fn media_seek(fraction: f64) {
    use windows::Win32::Media::MediaFoundation::MFP_POSITIONTYPE_100NS;
    let Some(mp) = current_player() else { return };
    unsafe {
        let Ok(d) = mp.GetDuration(&MFP_POSITIONTYPE_100NS) else { return };
        let Ok(total) = i64::try_from(&d) else { return };
        let at = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from((total as f64 * fraction.clamp(0.0, 1.0)) as i64);
        let _ = mp.SetPosition(&MFP_POSITIONTYPE_100NS, &at);
    }
}

/// Playback state for the controls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaState {
    pub playing: bool,
    /// Seconds.
    pub position: f64,
    pub duration: f64,
}

/// The player's state, `None` without a player. STA thread.
pub fn media_state() -> Option<MediaState> {
    use windows::Win32::Media::MediaFoundation::MFP_POSITIONTYPE_100NS;
    let mp = current_player()?;
    unsafe {
        let secs = |v: windows::core::Result<windows::Win32::System::Com::StructuredStorage::PROPVARIANT>| v.ok().and_then(|v| i64::try_from(&v).ok()).map_or(0.0, |t| t as f64 / 1e7);
        Some(MediaState {
            // a play that is about to start counts as playing (the button doesn't flicker)
            playing: playing_now(&mp),
            position: secs(mp.GetPosition(&MFP_POSITIONTYPE_100NS)),
            duration: secs(mp.GetDuration(&MFP_POSITIONTYPE_100NS)),
        })
    }
}

/// Moves the player's video (pane resized / window moved). Preview STA thread.
pub fn media_reposition(rect: RECT) {
    let target = HOST.with(|h| h.borrow().as_ref().filter(|x| x.player.is_some() && x.owner != 0).map(|x| (x.hwnd, x.owner)));
    if let Some((hwnd, owner)) = target {
        attach_and_position(hwnd, owner, rect);
        if let Some(mp) = current_player() {
            unsafe {
                let _ = mp.UpdateVideo();
            }
        }
    }
}

/// Stops and releases our player (the file is closed).
fn stop_player() {
    let p = HOST.with(|h| h.borrow_mut().as_mut().and_then(|x| x.player.take()));
    if let Some(p) = p {
        unsafe {
            let _ = p.mp.Shutdown();
        }
    }
}

fn is_window_alive(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    hwnd != 0 && unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() }
}

/// Whether `owner` exists and is not minimized: a minimized app window must never have the
/// hosted preview window shown over the desktop (issue 4315).
fn owner_can_show(owner: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::IsIconic;
    is_window_alive(owner) && !unsafe { IsIconic(HWND(owner as *mut _)).as_bool() }
}

/// Hides `hwnd` asynchronously and clears its cross-thread owner without synchronously waiting on
/// either thread's message queue (issues 146 and 471).
///
/// On the host's own thread (the preview STA: `hide`, `media_play`, `show`) it is hidden at once instead:
/// `ShowWindowAsync` posts the hide to that same thread's queue, so when a show came in the same batch of
/// jobs (DirectLook moving through 4K videos: the last one's `hide`, then the next one's `media_play`) the
/// window was shown first and hidden after it, and the next video played behind a black window.
unsafe fn detach_window(hwnd: HWND) {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, GetWindowThreadProcessId, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW};
    unsafe {
        if GetWindowThreadProcessId(hwnd, None) == GetCurrentThreadId() {
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE);
        } else {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, 0);
    }
    SHOWN_OWNER.store(0, Ordering::SeqCst);
}

/// Ensures the preview STA's host popup exists, always created unowned and hidden so creation
/// never synchronizes with the UI thread. Ownership is attached only after a preview finishes
/// loading (issue 471).
fn ensure_host_window(kind: HostKind) -> Option<HWND> {
    // MFPlay's last frame can survive Shutdown and hide, then stretch over a PDF until its
    // handler paints. Keep the window across files of one kind, never across renderers.
    let old = HOST.with(|h| h.borrow_mut().take_if(|x| x.kind != kind));
    if let Some(old) = old {
        destroy_host(old);
    }
    HOST.with(|h| {
        let mut h = h.borrow_mut();
        if let Some(host) = h.as_ref() {
            return Some(host.hwnd);
        }
        unsafe {
            let inst = GetModuleHandleW(None).ok()?;
            let class = w!("rustyfiles-preview-host");
            // CS_DBLCLKS: the picture's double click arrives as one (see WM_LBUTTONDBLCLK)
            let wc = WNDCLASSW {
                style: windows::Win32::UI::WindowsAndMessaging::CS_DBLCLKS,
                lpfnWndProc: Some(wndproc),
                hInstance: inst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0),
                class,
                w!(""),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .ok()?;
            // a playing video or a document in this popup lies over the glass window: while there is glass it must not be captured and
            // bent into it (and a video would keep the glass redrawing at its frame rate)
            crate::glass::exclude_from_capture(hwnd.0 as isize, true);
            *h = Some(Host { hwnd, kind, owner: 0, path: None, handler: None, player: None });
            SHOWN.store(hwnd.0 as isize, Ordering::SeqCst);
            SHOWN_OWNER.store(0, Ordering::SeqCst);
            Some(hwnd)
        }
    })
}

fn unload(handler: Option<IPreviewHandler>) {
    if let Some(ph) = handler {
        // a handler that stopped answering is let go without a word: Unload and even Release would be calls into it and wait
        if ph.as_raw() as usize == ABANDONED.load(Ordering::SeqCst) {
            std::mem::forget(ph);
            return;
        }
        unsafe {
            let _ = ph.Unload();
        }
    }
}

// ------------------------------------------------------------------ a handler that stops answering

/// The types whose preview handler stopped answering while it was shown, this session (lowercase, with the dot). They are not
/// previewed again: the pane shows what it shows for a type without a handler.
static HUNG_TYPES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// The handler that stopped answering (its interface pointer): [`unload`] lets it go without calling it.
static ABANDONED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How long a handler's window may take to answer before it counts as stopped (Windows itself calls a window hung after 5 s).
const ANSWER_WITHIN_MS: u32 = 5000;
/// How often a shown handler is asked.
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

fn type_of(path: &Path) -> Option<String> {
    path.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
}

/// Whether `path`'s type had its handler stop answering this session.
pub fn stopped_answering(path: &Path) -> bool {
    type_of(path).is_some_and(|t| HUNG_TYPES.lock().unwrap_or_else(|e| e.into_inner()).contains(&t))
}

/// Watches the handler just shown for `path` in `host` while generation `epoch` lasts: every [`WATCH_EVERY`] each window the handler
/// put in the host is asked to answer. One that does not within [`ANSWER_WITHIN_MS`] (it hangs) has the host taken off the app
/// window and hidden at once, without waiting on any thread, the handler let go, and the type is not previewed again this session.
///
/// WHY (issue 748: right-clicking an .epub froze rustyfiles with the preview pane open; with it closed it never did; the machine has
/// Readest, calibre and SumatraPDF, one of which previews .epub). A preview handler is someone else's code running in Windows'
/// `prevhost.exe`; its window sits in ours, so when it hangs, the window it sits in stops answering too. Whatever the handler does,
/// it must not take the file manager with it (modular isolation).
fn watch_shown(epoch: u64, host: HWND, handler: usize, path: &Path) {
    let (host, kind) = (host.0 as isize, type_of(path).unwrap_or_default());
    let _ = std::thread::Builder::new().name("preview-watch".into()).spawn(move || {
        loop {
            std::thread::sleep(WATCH_EVERY);
            if GEN.load(Ordering::SeqCst) != epoch {
                return;
            }
            let host = HWND(host as *mut _);
            if handler_windows(host).into_iter().all(answers) {
                continue;
            }
            if GEN.load(Ordering::SeqCst) != epoch {
                return;
            }
            log::warn!("preview: the handler for {kind} files stopped answering; its preview is put away and {kind} files are not previewed again until rustyfiles restarts");
            HUNG_TYPES.lock().unwrap_or_else(|e| e.into_inner()).push(kind.clone());
            ABANDONED.store(handler, Ordering::SeqCst);
            GEN.fetch_add(1, Ordering::SeqCst);
            unsafe { detach_window(host) };
            return;
        }
    });
}

/// How long a handler may take to load a file before the preview goes on without it. Long: Office's first start on a slow disk, or a
/// large file on a share, is no hang.
const LOAD_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Watches the handler that is loading `path` for generation `epoch` until what this returns is dropped. One that takes longer than
/// `limit` has its type marked as [`watch_shown`] marks it, and `leave` is called to go on without the thread it holds. If the load
/// does end later, it was only slow: the type is previewed again.
///
/// WHY (issue 9033): [`watch_shown`] begins when the handler has loaded, so one that hangs in the load was watched by nobody.
fn watch_load(epoch: u64, path: &Path, limit: std::time::Duration, leave: impl FnOnce() + Send + 'static) -> std::sync::mpsc::Sender<()> {
    let (loading, ended) = std::sync::mpsc::channel::<()>();
    let kind = type_of(path).unwrap_or_default();
    let _ = std::thread::Builder::new().name("preview-load-watch".into()).spawn(move || {
        if ended.recv_timeout(limit) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            return;
        }
        log::warn!("preview: the handler for {kind} files has been loading for over {} s; previews go on without it", limit.as_secs());
        HUNG_TYPES.lock().unwrap_or_else(|e| e.into_inner()).push(kind.clone());
        // (only if nothing newer was asked for meanwhile)
        let _ = GEN.compare_exchange(epoch, epoch.wrapping_add(1), Ordering::SeqCst, Ordering::SeqCst);
        leave();
        let _ = ended.recv();
        HUNG_TYPES.lock().unwrap_or_else(|e| e.into_inner()).retain(|t| *t != kind);
        log::info!("preview: the handler for {kind} files has loaded after all");
    });
    loading
}

/// The windows directly in `host` (the handler's own).
fn handler_windows(host: HWND) -> Vec<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{GW_CHILD, GW_HWNDNEXT, GetWindow};
    let mut out = Vec::new();
    let mut next = unsafe { GetWindow(host, GW_CHILD) }.ok();
    while let Some(w) = next.filter(|w| !w.0.is_null()) {
        out.push(w);
        if out.len() >= 8 {
            break;
        }
        next = unsafe { GetWindow(w, GW_HWNDNEXT) }.ok();
    }
    out
}

/// Whether `w` takes a message within [`ANSWER_WITHIN_MS`] (a window Windows already knows is hung fails at once).
fn answers(w: HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL};
    let r = unsafe { SendMessageTimeoutW(w, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, ANSWER_WITHIN_MS, None) };
    // (a window that is gone is not a hang)
    r.0 != 0 || !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(w)) }.as_bool()
}

/// Theme colors for handlers that support it (dark mode text/background).
pub struct Colors {
    pub background: u32,
    pub text: u32,
}

/// Starts a new preview generation for `owner` on the UI thread; pass the returned token to
/// [`show_gen`] on `crate::sta::run_preview` so a subsequent hide, switch, or window close cancels
/// an in-flight load before it attaches to `owner`.
pub fn begin_show(owner: isize) -> u64 {
    PENDING_OWNER.store(owner, Ordering::SeqCst);
    GEN.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
}

/// Shows `path` over `rect` (screen pixels). Returns false if no handler could preview it.
/// Call on the preview STA thread.
pub fn show(owner: isize, path: &Path, rect: RECT, colors: &Colors) -> bool {
    let epoch = GEN.load(Ordering::SeqCst);
    show_gen(epoch, owner, path, rect, colors)
}

/// Like [`show`], cancelling without attaching if [`begin_show`], [`detach_for_hide`], or
/// [`detach_from`] advanced the generation while the handler was loading (issue 471).
pub fn show_gen(epoch: u64, owner: isize, path: &Path, rect: RECT, colors: &Colors) -> bool {
    if GEN.load(Ordering::SeqCst) != epoch || !owner_can_show(owner) || stopped_answering(path) || kept_off(path) {
        return false;
    }
    let Some(hwnd) = ensure_host_window(HostKind::Handler) else { return false };
    let same = HOST.with(|h| h.borrow().as_ref().is_some_and(|x| x.owner == owner && x.path.as_deref() == Some(path) && x.handler.is_some()));
    if same {
        attach_and_position(hwnd, owner, rect);
        HOST.with(|h| {
            if let Some(ph) = h.borrow().as_ref().and_then(|x| x.handler.clone()) {
                let r = client_rect(rect);
                unsafe {
                    let _ = ph.SetRect(&r);
                }
            }
        });
        return true;
    }
    // Detach from the UI window and hide BEFORE unloading the old handler or loading the new one:
    // while `hwnd` has no owner, slow COM/PDF preview teardown or initialization can never form a
    // cross-thread Win32 wait chain with the UI thread (issue 471).
    unsafe { detach_window(hwnd) };
    let old = HOST.with(|h| h.borrow_mut().as_mut().and_then(|x| {
        x.owner = 0;
        x.path = None;
        x.handler.take()
    }));
    unload(old);
    if GEN.load(Ordering::SeqCst) != epoch || !owner_can_show(owner) {
        return false;
    }
    // Size the hidden, unowned host to the target dimensions before SetWindow/DoPreview so the
    // handler lays out its initial view at the right client rect without being visible or owned.
    position_hidden(hwnd, rect);
    let loading = watch_load(epoch, path, LOAD_WITHIN, || {
        crate::sta::replace_preview_thread(LOAD_WITHIN / 2);
    });
    let loaded = load(hwnd, path, rect, colors);
    drop(loading);
    let Some(ph) = loaded else {
        return false;
    };
    if GEN.load(Ordering::SeqCst) != epoch || !owner_can_show(owner) {
        unload(Some(ph));
        return false;
    }
    HOST.with(|h| {
        if let Some(x) = h.borrow_mut().as_mut() {
            x.owner = owner;
            x.path = Some(path.to_path_buf());
            x.handler = Some(ph.clone());
        }
    });
    attach_and_position(hwnd, owner, rect);
    let r = client_rect(rect);
    unsafe {
        let _ = ph.SetRect(&r);
    }
    watch_shown(epoch, hwnd, ph.as_raw() as usize, path);
    true
}

fn client_rect(rect: RECT) -> RECT {
    RECT { left: 0, top: 0, right: (rect.right - rect.left).max(1), bottom: (rect.bottom - rect.top).max(1) }
}

/// Shows `hwnd` far off the screen, unowned and without activating it, at `w` x `h` (see `load`).
fn show_off_screen(hwnd: HWND, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(hwnd, None, -32000, -32000, w.max(1), h.max(1), SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
    }
}

/// Sizes and moves `hwnd` while it remains hidden and unowned.
fn position_hidden(hwnd: HWND, rect: RECT) {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    unsafe {
        let _ = SetWindowPos(hwnd, None, rect.left, rect.top, w, h, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS);
    }
}

/// Attaches `hwnd` to `owner` (if not already attached), places it over `rect` directly above
/// `owner`, and shows it WITHOUT raising `owner` or jumping above another app that has since come
/// to the front (issues 75 and 471). A window already attached and shown at `rect` is left alone.
fn attach_and_position(hwnd: HWND, owner: isize, rect: RECT) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_HWNDPREV, GWL_EXSTYLE, GWLP_HWNDPARENT, GetWindow, GetWindowLongPtrW, GetWindowRect,
        HWND_NOTOPMOST, HWND_TOPMOST, IsWindowVisible, SetWindowLongPtrW, WS_EX_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    };
    if !owner_can_show(owner) {
        unsafe { detach_window(hwnd) };
        PLACED.with(|p| p.set(None));
        return;
    }
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    let already_owned = SHOWN_OWNER.load(Ordering::SeqCst) == owner;
    unsafe {
        let mut now = RECT::default();
        if already_owned
            && IsWindowVisible(hwnd).as_bool()
            && GetWindowRect(hwnd, &mut now).is_ok()
            && (now.left, now.top, now.right - now.left, now.bottom - now.top) == (rect.left, rect.top, w, h)
        {
            return;
        }
        if !already_owned {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner);
            SHOWN_OWNER.store(owner, Ordering::SeqCst);
        }
        let mut flags = SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS;
        let mut to_top = false;
        let insert_after = if already_owned && IsWindowVisible(hwnd).as_bool() {
            flags |= SWP_NOZORDER;
            None
        } else {
            let owner_hwnd = HWND(owner as *mut _);
            let owner_topmost = GetWindowLongPtrW(owner_hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let above = GetWindow(owner_hwnd, GW_HWNDPREV).ok().filter(|p| !p.0.is_null());
            match above {
                Some(p) if p == hwnd => {
                    flags |= SWP_NOZORDER;
                    None
                }
                // Behind a topmost window would promote a non-topmost host to topmost; a topmost
                // window above an ordinary owner means the owner is already the top ordinary window.
                Some(p) if owner_topmost || (GetWindowLongPtrW(p, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0) => Some(p),
                Some(_) | None if owner_topmost => Some(HWND_TOPMOST),
                // The owner is the top ordinary window. HWND_TOP is not enough when DirectLook does not have the focus
                // (opened without it, the keyboard still in the list): Windows keeps the host under the active window, so
                // under its owner, and a video played behind DirectLook's window, black, until the window was clicked.
                // Topmost and back puts it at the top of the ordinary windows the way `raise_without_focus` raises the owner.
                _ => {
                    flags |= SWP_NOZORDER;
                    to_top = true;
                    None
                }
            }
        };
        let _ = SetWindowPos(hwnd, insert_after, rect.left, rect.top, w, h, flags);
        if to_top {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
        }
    }
    PLACED.with(|p| p.set(Some((hwnd, rect))));
    apply_holes(hwnd, rect);
}

// ------------------------------------------------------------------ holes for what the app draws over the preview

thread_local! {
    /// Rectangles (screen pixels) where the app window draws something that must show over the hosted preview: its tooltips.
    static HOLES: RefCell<Vec<RECT>> = const { RefCell::new(Vec::new()) };
    /// Where the host was last placed (screen pixels), and whether it has a window region now.
    static PLACED: std::cell::Cell<Option<(HWND, RECT)>> = const { std::cell::Cell::new(None) };
    static HAS_REGION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Cuts `holes` (screen pixels) out of the hosted preview, so that what the app window draws there shows; an empty list closes them.
/// Call on the preview STA thread.
///
/// WHY: the preview handler's window (Edge's PDF viewer, Word, a video) is a window of its own that lies over the app window, and a
/// tooltip is drawn inside the app window: a toolbar button's tooltip that reaches into the preview pane was cut off by the PDF
/// (issue 1164).
/// A window region on the host takes the handler's windows away from just that rectangle, without a window of its own per tooltip.
pub fn set_holes(holes: Vec<RECT>) {
    HOLES.with(|h| *h.borrow_mut() = holes);
    if let Some((hwnd, at)) = PLACED.with(|p| p.get()) {
        apply_holes(hwnd, at);
    }
}

/// Whether the preview host window was made in this process (and was not destroyed since): any thread. Without one there is
/// nothing to cut holes in, and asking the preview thread would only start it.
pub fn host_exists() -> bool {
    SHOWN.load(Ordering::SeqCst) != 0
}

/// The parts of `holes` (screen pixels) that lie on a host placed `at`, in the host's own coordinates.
fn holes_in(at: RECT, holes: &[RECT]) -> Vec<RECT> {
    holes
        .iter()
        .filter_map(|r| {
            let (left, top, right, bottom) = (r.left.max(at.left), r.top.max(at.top), r.right.min(at.right), r.bottom.min(at.bottom));
            (left < right && top < bottom).then_some(RECT { left: left - at.left, top: top - at.top, right: right - at.left, bottom: bottom - at.top })
        })
        .collect()
}

/// Gives the host placed `at` a window region without the holes that lie on it, or none when none does.
fn apply_holes(hwnd: HWND, at: RECT) {
    let holes = HOLES.with(|h| holes_in(at, &h.borrow()));
    if !holes.is_empty() || HAS_REGION.with(|r| r.get()) {
        let cut = cut_region(hwnd, ((at.right - at.left).max(1), (at.bottom - at.top).max(1)), &holes);
        HAS_REGION.with(|r| r.set(cut));
    }
}

/// [`set_holes`] for a video's window that is not the host (rustdecoder's), wherever it is now. Any thread.
pub fn set_holes_of(hwnd: isize, holes: &[RECT]) {
    let (hwnd, mut at) = (HWND(hwnd as *mut _), RECT::default());
    if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut at) }.is_ok() {
        // (larger than any window: one that grows meanwhile is not cut off at its old size)
        cut_region(hwnd, (i16::MAX.into(), i16::MAX.into()), &holes_in(at, holes));
    }
}

/// Gives the window a region of `size` without `holes` (its own coordinates), or none when there is no hole. Whether it has one now.
fn cut_region(hwnd: HWND, size: (i32, i32), holes: &[RECT]) -> bool {
    use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, SetWindowRgn};
    unsafe {
        if holes.is_empty() {
            SetWindowRgn(hwnd, None, true);
            return false;
        }
        let rgn = CreateRectRgn(0, 0, size.0, size.1);
        for r in holes {
            let hole = CreateRectRgn(r.left, r.top, r.right, r.bottom);
            CombineRgn(Some(rgn), Some(rgn), Some(hole), RGN_DIFF);
            let _ = DeleteObject(hole.into());
        }
        // (the system owns the region once it is set)
        let set = SetWindowRgn(hwnd, Some(rgn), true) != 0;
        if !set {
            let _ = DeleteObject(rgn.into());
        }
        set
    }
}

/// Instantiates a preview handler, preferring its out-of-process `prevhost.exe` COM surrogate
/// (`CLSCTX_LOCAL_SERVER`) over in-process activation (`CLSCTX_INPROC_SERVER`).
///
/// WHY (issue 471): Windows' built-in Microsoft Edge PDF preview handler registers both
/// `InProcServer32` (`PdfPreviewHandler.dll`, WebView2) and an AppID surrogate (`prevhost.exe`).
/// Asking for `CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER` caused COM to prefer in-process
/// loading on our STA thread, where WebView2's child HWND and synchronous Win32 calls deadlocked
/// against the main UI window (`EventID 1002, HangType: Cross-thread`). Explorer isolates preview
/// handlers in `prevhost.exe` by activating `CLSCTX_LOCAL_SERVER` first.
unsafe fn create_handler(clsid: &GUID) -> Option<IPreviewHandler> {
    unsafe {
        CoCreateInstance(clsid, None, CLSCTX_LOCAL_SERVER)
            .or_else(|_| CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER))
            .ok()
    }
}

fn load(hwnd: HWND, path: &Path, rect: RECT, colors: &Colors) -> Option<IPreviewHandler> {
    // (a handler that does not show the copy gets the file itself, as every other kind does)
    if let Some(copy) = pdf_in_memory(path)
        && let Some(ph) = load_from(hwnd, path, Some(&copy), rect, colors)
    {
        return Some(ph);
    }
    load_from(hwnd, path, None, rect, colors)
}

/// The largest PDF that is shown from a copy in memory.
const PDF_COPY_MAX: u64 = 64 << 20;

/// A PDF's bytes as a stream of their own, so that the file is not open while it is shown. `None` for other kinds, larger files and
/// files that cannot be read.
///
/// WHY (issue 2631): the handler keeps its stream for as long as the preview stands. The stream on the file lets other programs read
/// and write it, but not remove or replace it (`SHCreateStreamOnFileEx` has no way to share that), and that is how Illustrator saves
/// and Nextcloud brings a new version: both were refused while the file was only selected.
fn pdf_in_memory(path: &Path) -> Option<windows::Win32::System::Com::IStream> {
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) {
        return None;
    }
    // 7: shared for reading, writing and removing, for the moment it is read
    let file = std::fs::OpenOptions::new().read(true).share_mode(7).open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 || size > PDF_COPY_MAX {
        return None;
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(PDF_COPY_MAX).read_to_end(&mut bytes).ok()?;
    unsafe { windows::Win32::UI::Shell::SHCreateMemStream(Some(&bytes)) }
}

fn load_from(hwnd: HWND, path: &Path, copy: Option<&windows::Win32::System::Com::IStream>, rect: RECT, colors: &Colors) -> Option<IPreviewHandler> {
    let clsid = handler_for(path)?;
    unsafe {
        let ph = create_handler(&clsid)?;
        let wpath = wide(path);
        let mut ok = false;
        // The stream goes first (issue 2631: a PDF shown in the pane could not be saved over
        // by another program until the pane closed). Handed the path the handler opens the file
        // itself and can hold it against writes. The stream here is opened sharing read and
        // write. Another program can still save over the file while the preview shows it. A
        // handler with no stream route or one that refuses the stream keeps the path routes.
        if let Some(copy) = copy {
            ph.cast::<IInitializeWithStream>().ok()?.Initialize(copy, STGM_READ.0).ok()?;
            ok = true;
        } else if let Ok(init) = ph.cast::<IInitializeWithStream>() {
            // (the `\\?\` form for the stream alone: past 260 characters a plain path is not found here and the pane stayed empty;
            // the shell's item below takes only the plain one)
            let long = crate::wide::long_path(path);
            if let Ok(stream) = SHCreateStreamOnFileEx(PCWSTR(long.as_ptr()), (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None) {
                ok = init.Initialize(&stream, STGM_READ.0).is_ok();
            }
        }
        if !ok {
            if let Ok(init) = ph.cast::<IInitializeWithItem>() {
                if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                    ok = init.Initialize(&item, STGM_READ.0).is_ok();
                }
            }
        }
        if !ok {
            if let Ok(init) = ph.cast::<IInitializeWithFile>() {
                ok = init.Initialize(PCWSTR(wpath.as_ptr()), STGM_READ.0).is_ok();
            }
        }
        if !ok {
            return None;
        }
        if let Ok(vis) = ph.cast::<IPreviewHandlerVisuals>() {
            let _ = vis.SetBackgroundColor(COLORREF(bgr(colors.background)));
            let _ = vis.SetTextColor(COLORREF(bgr(colors.text)));
        }
        let r = client_rect(rect);
        ph.SetWindow(hwnd, &r).ok()?;
        if ph.DoPreview().is_err() {
            // Excel's handler refuses a hidden host (0x80070006 on Windows 10, issue 1308: an empty pane where File Explorer shows
            // the sheet). Once more with the host shown off the screen, still unowned and not activated, so the rule of the hidden
            // host (issue 471) holds for every handler that takes it; `attach_and_position` then brings it over the pane.
            show_off_screen(hwnd, r.right, r.bottom);
            ph.DoPreview().ok()?;
        }
        Some(ph)
    }
}

/// 0xRRGGBB → COLORREF 0x00BBGGRR
fn bgr(c: u32) -> u32 {
    ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

/// Hides the host and unloads the handler (frees the document). Call on the preview STA thread.
pub fn hide() {
    stop_player();
    let (hwnd, handler) = HOST.with(|h| match h.borrow_mut().as_mut() {
        Some(x) => {
            x.owner = 0;
            x.path = None;
            (Some(x.hwnd), x.handler.take())
        }
        None => (None, None),
    });
    if let Some(hwnd) = hwnd {
        unsafe { detach_window(hwnd) };
    }
    unload(handler);
}

/// Before `paths` are deleted or moved: when the preview shows one of them (or something inside one), the handler is unloaded and
/// the file let go. Waits at most `limit` for the preview thread. Call from a worker, never from the interface thread.
///
/// WHY (issue 1134: a PDF on a network share "disappears and comes back at once" when deleted, while doc, txt and ppt files delete;
/// with the preview pane closed it deletes). A preview handler keeps the document open while it shows it (Edge's PDF previewer
/// does), and a share refuses to delete a file that is open, so the delete failed and the list showed the file again.
pub fn release_paths(paths: &[PathBuf], limit: std::time::Duration) -> bool {
    if SHOWN.load(Ordering::SeqCst) == 0 && PENDING_OWNER.load(Ordering::SeqCst) == 0 {
        return false;
    }
    let paths = paths.to_vec();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    crate::sta::run_preview(move |_| {
        let showing = HOST.with(|h| h.borrow().as_ref().and_then(|x| x.path.clone()));
        let hit = showing.is_some_and(|s| paths.iter().any(|p| s.starts_with(p)));
        if hit {
            GEN.fetch_add(1, Ordering::SeqCst);
            hide();
        }
        let _ = tx.send(hit);
    });
    let released = rx.recv_timeout(limit).unwrap_or(false);
    if released {
        log::info!("preview: let go of the file it showed before it is deleted");
    }
    released
}

/// How long [`keep_off`] holds: long enough for the pane's next frames after a question closed and for the try itself.
const KEEP_OFF: std::time::Duration = std::time::Duration::from_secs(5);

static KEPT_OFF: std::sync::Mutex<Option<(Vec<PathBuf>, std::time::Instant)>> = std::sync::Mutex::new(None);

/// `paths` are not loaded into the preview for a moment. Call before [`release_paths`] when an operation on them is tried again.
///
/// WHY (issue 8326): the preview is hidden while a question stands over it and comes back in the frame after the answer. That could
/// be just after `release_paths` had looked and found nothing: the file was then opened again under the second try, every time.
pub fn keep_off(paths: &[PathBuf]) {
    *KEPT_OFF.lock().unwrap() = Some((paths.to_vec(), std::time::Instant::now()));
}

fn kept_off(path: &Path) -> bool {
    KEPT_OFF.lock().unwrap().as_ref().is_some_and(|(paths, since)| since.elapsed() < KEEP_OFF && paths.iter().any(|p| path.starts_with(p)))
}

/// The host window, its currently attached owner, and the latest owner with a pending show —
/// readable from any thread (the host itself lives on the preview STA thread). 0: none.
static SHOWN: AtomicIsize = AtomicIsize::new(0);
static SHOWN_OWNER: AtomicIsize = AtomicIsize::new(0);
static PENDING_OWNER: AtomicIsize = AtomicIsize::new(0);
/// Monotonic generation counter bumped on show/hide/detach so stale in-flight loads abort.
static GEN: AtomicU64 = AtomicU64::new(0);

/// Immediately cancels any in-flight preview load and detaches/hides the host window from the UI
/// thread without waiting on the preview STA thread. Call before queuing [`hide`] on
/// `crate::sta::run_preview`.
pub fn detach_for_hide() {
    GEN.fetch_add(1, Ordering::SeqCst);
    PENDING_OWNER.store(0, Ordering::SeqCst);
    let host = SHOWN.load(Ordering::SeqCst);
    if host != 0 {
        unsafe { detach_window(HWND(host as *mut _)) };
    }
}

/// Cancels any in-flight preview load and hides/detaches the host window when `owner` currently
/// owns or is loading it, leaving another window's preview untouched (issue 4315). Unlike
/// [`detach_from`], keeps the reusable host window alive for when `owner` becomes visible again.
pub fn hide_for_owner(owner: isize) {
    if owner == 0 {
        return;
    }
    let attached = SHOWN_OWNER.load(Ordering::SeqCst);
    let pending = PENDING_OWNER.load(Ordering::SeqCst);
    if attached != owner && pending != owner {
        return;
    }
    GEN.fetch_add(1, Ordering::SeqCst);
    let _ = PENDING_OWNER.compare_exchange(owner, 0, Ordering::SeqCst, Ordering::SeqCst);
    let host = SHOWN.load(Ordering::SeqCst);
    if host != 0 && attached == owner {
        unsafe { detach_window(HWND(host as *mut _)) };
    }
    crate::sta::run_preview(move |_| hide_owned_by(owner));
}

/// The process is about to end: whatever is shown or loading is hidden and its handler released, waiting at most `limit` for the
/// preview thread. Does nothing when nothing was ever shown.
pub fn let_go(limit: std::time::Duration) {
    if SHOWN.load(Ordering::SeqCst) == 0 && PENDING_OWNER.load(Ordering::SeqCst) == 0 {
        return;
    }
    detach_for_hide();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    crate::sta::run_preview(move |_| {
        hide();
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(limit);
}

fn hide_owned_by(owner: isize) {
    let owned = HOST.with(|h| h.borrow().as_ref().is_some_and(|x| x.owner == owner));
    if owned {
        hide();
    }
}

/// The app window `owner` is about to close. Call on ITS thread, before it is destroyed.
///
/// WHY (issue 146: an app's Open dialog, a PDF previewed in it, "after opening the preview window stays. I have to quit the program
/// to close it"; issue 471: cross-thread hang with PDF preview). The host is owned by the app window but lives on the preview STA
/// thread. Destroying an owner destroys its owned windows, and for one of another thread Windows asks that thread and WAITS: while
/// the STA thread was busy in the PDF preview handler, the app window's thread hung inside its own DestroyWindow. So the host is
/// detached and hidden asynchronously first (and any in-flight load for `owner` is cancelled via `GEN`), and the preview STA thread
/// unloads the handler and destroys it when it gets to it.
pub fn detach_from(owner: isize) {
    let attached = SHOWN_OWNER.load(Ordering::SeqCst);
    let pending = PENDING_OWNER.load(Ordering::SeqCst);
    if attached != owner && pending != owner {
        return;
    }
    GEN.fetch_add(1, Ordering::SeqCst);
    let _ = PENDING_OWNER.compare_exchange(owner, 0, Ordering::SeqCst, Ordering::SeqCst);
    let host = SHOWN.load(Ordering::SeqCst);
    if host != 0 && attached == owner {
        unsafe { detach_window(HWND(host as *mut _)) };
    }
    crate::sta::run_preview(move |_| owner_closed(owner));
}

/// The app window `owner` is gone: if the host is its, the handler is unloaded and the host window destroyed. Call on the preview STA
/// thread. (The host is owned by the app window but lives on this thread, and Windows does not destroy an owned window of another
/// thread with its owner: a file picker's PDF preview stayed on the screen after the picker closed, issue 146.)
pub fn owner_closed(owner: isize) {
    let old = HOST.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_some_and(|x| x.owner == owner) { h.take() } else { None }
    });
    let Some(old) = old else { return };
    destroy_host(old);
}

fn destroy_host(old: Host) {
    unsafe { detach_window(old.hwnd) };
    unload(old.handler);
    if let Some(p) = old.player {
        unsafe {
            let _ = p.mp.Shutdown();
        }
    }
    crate::glass::exclude_from_capture(old.hwnd.0 as isize, false);
    PLACED.with(|p| p.set(None));
    HAS_REGION.with(|r| r.set(false));
    let _ = SHOWN.compare_exchange(old.hwnd.0 as isize, 0, Ordering::SeqCst, Ordering::SeqCst);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(old.hwnd);
    }
}

/// Moves the visible host (window moved / pane resized) without reloading.
pub fn reposition(rect: RECT) {
    HOST.with(|h| {
        if let Some(x) = h.borrow().as_ref() {
            if x.handler.is_some() && x.owner != 0 {
                attach_and_position(x.hwnd, x.owner, rect);
                if let Some(ph) = &x.handler {
                    unsafe {
                        let _ = ph.SetRect(&client_rect(rect));
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod mf_tests {
    use super::*;

    /// The files Windows gives up are named at once, whether it says no while opening one or, for H.264 it has no decoder for, only
    /// when it is to play it.
    #[test]
    fn a_file_windows_cannot_play_is_said_to_have_failed() {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/look");
        std::thread::spawn(move || {
            crate::shell::ensure_com();
            let (tx, rx) = std::sync::mpsc::channel();
            set_media_events(move |e| {
                let _ = tx.send(e);
            });
            let no_video = std::env::temp_dir().join(format!("rf-no-video-{}.mp4", std::process::id()));
            std::fs::write(&no_video, b"not a film").unwrap();
            for path in [no_video.clone(), data.join("h264-422-10bit.mp4")] {
                media_play(0, &path, None);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                loop {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe { DispatchMessageW(&msg) };
                    }
                    if let Ok(e) = rx.try_recv() {
                        assert_eq!(e, MediaEvent::Failed(path.clone()));
                        break;
                    }
                    // (a graphics card that decodes 4:2:2 plays it: nothing to say then)
                    if media_state().is_some_and(|s| s.position > 0.0) {
                        break;
                    }
                    assert!(std::time::Instant::now() < until, "nothing was said about {}", path.display());
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                hide();
            }
            set_media_events(|_| {});
            let _ = std::fs::remove_file(no_video);
            if let Some(old) = HOST.with(|h| h.borrow_mut().take()) {
                destroy_host(old);
            }
        })
        .join()
        .unwrap();
    }

    /// MFPlay was given the path, and past 260 characters it takes none: a video or a sound only said it could not be played.
    #[test]
    fn a_file_past_260_characters_plays() {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::thread::spawn(move || {
            crate::shell::ensure_com();
            let (tx, rx) = std::sync::mpsc::channel();
            set_media_events(move |e| {
                let _ = tx.send(e);
            });
            let base = std::env::temp_dir().join(format!("rf-media-long-{}", std::process::id()));
            let deep = base.join("a".repeat(120)).join("b".repeat(120));
            std::fs::create_dir_all(&deep).unwrap();
            // half a second of silence, 8 kHz
            let mut wav = [b"RIFF".as_slice(), &8036u32.to_le_bytes(), b"WAVEfmt ", &[16, 0, 0, 0, 1, 0, 1, 0, 0x40, 0x1F, 0, 0, 0x80, 0x3E, 0, 0, 2, 0, 16, 0], b"data"].concat();
            wav.extend(8000u32.to_le_bytes());
            wav.resize(wav.len() + 8000, 0);
            let plays = |file: &Path| {
                std::fs::write(file, &wav).unwrap();
                media_play(0, file, None);
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                let plays = loop {
                    let mut msg = MSG::default();
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe { DispatchMessageW(&msg) };
                    }
                    if rx.try_recv().is_ok() || std::time::Instant::now() > until {
                        break false;
                    }
                    if media_state().is_some_and(|s| s.position > 0.0) {
                        break true;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                };
                hide();
                plays
            };
            // (a machine with no sound device plays neither)
            let (short, long) = (plays(&base.join("a.wav")), plays(&deep.join("a.wav")));
            set_media_events(|_| {});
            if let Some(old) = HOST.with(|h| h.borrow_mut().take()) {
                destroy_host(old);
            }
            let _ = std::fs::remove_dir_all(&base);
            if !short {
                eprintln!("no sound can be played here, skipped");
                return;
            }
            assert!(long, "it was said not to play");
        })
        .join()
        .unwrap();
    }

    /// Serializes tests that touch the process-global preview host state (`GEN`, `SHOWN`, `SHOWN_OWNER`).
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn the_zone_is_read_from_the_stream_a_download_carries() {
        // as Edge and Chrome write it, and as Outlook writes it for an attachment
        assert_eq!(zone_of("[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.com/\r\nHostUrl=https://example.com/a.docx\r\n"), Some(3));
        assert_eq!(zone_of("[ZoneTransfer]\nZoneId=4"), Some(4));
        assert_eq!(zone_of("\u{feff}[ZoneTransfer]\r\n  ZoneId=1  \r\n"), Some(1));
        for odd in ["", "[ZoneTransfer]", "ZoneId=", "ZoneId=three", "HostUrl=https://x/ZoneId=3"] {
            assert_eq!(zone_of(odd), None, "{odd:?}");
        }
    }

    #[test]
    fn a_file_is_from_the_internet_only_with_the_internet_or_restricted_zone() {
        let dir = std::env::temp_dir().join(format!("rf-zone-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.docx");
        std::fs::write(&file, b"PK\x03\x04").unwrap();
        assert!(!from_the_internet(&file));
        for (zone, expected) in [(0, false), (1, false), (2, false), (3, true), (4, true)] {
            let mut stream = file.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            std::fs::write(&stream, format!("[ZoneTransfer]\r\nZoneId={zone}\r\n")).unwrap();
            assert_eq!(from_the_internet(&file), expected, "zone {zone}");
        }
        assert!(!from_the_internet(&dir.join("missing.docx")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn h264_has_a_decoder_and_unknown_codecs_dont() {
        // Windows always ships an H.264 decoder
        assert!(super::mf_decodes("h264"));
        assert!(!super::mf_decodes("prores"));
        assert!(!super::mf_decodes("AV1 (Main Profile)"), "MFPlay can't play it, whatever is installed");
        // HEVC comes from a Store extension: print, don't assert
        eprintln!("hevc decoder: {}", super::mf_decodes("hevc"));
    }

    #[test]
    fn detach_for_hide_advances_generation_so_stale_show_is_skipped() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = begin_show(0x1234);
        detach_for_hide();
        assert_ne!(GEN.load(Ordering::SeqCst), epoch);
        // Stale generation exits immediately without requiring a real HWND or handler
        assert!(!show_gen(epoch, 0x1234, Path::new(r"C:\nonexistent.pdf"), RECT { left: 0, top: 0, right: 100, bottom: 100 }, &Colors { background: 0, text: 0 }));
    }

    #[test]
    fn a_process_about_to_end_leaves_nothing_shown_or_loading() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let _ = ensure_host_window(HostKind::Handler);
            HOST.with(|h| {
                let mut h = h.borrow_mut();
                let host = h.as_mut().unwrap();
                host.owner = 0x1234;
                host.path = Some(r"C:\pages\report.html".into());
            });
            let _ = tx.send(());
        });
        rx.recv().unwrap();
        let epoch = begin_show(0x1234);
        let_go(std::time::Duration::from_secs(10));
        assert_ne!(GEN.load(Ordering::SeqCst), epoch, "a page still loading is given up");
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let left = HOST.with(|h| h.borrow().as_ref().map(|x| (x.owner, x.path.is_some(), x.handler.is_some())));
            // the window goes too: one left on this thread is not named in `SHOWN` again once another test has cleared it
            owner_closed(0);
            let _ = tx.send(left);
        });
        assert_eq!(rx.recv().unwrap(), Some((0, false, false)));
    }

    #[test]
    fn a_document_never_inherits_a_hidden_video_window() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let video = ensure_host_window(HostKind::Media).unwrap();
        hide();
        let document = ensure_host_window(HostKind::Handler).unwrap();
        assert!(!is_window_alive(video.0 as isize));
        assert_eq!(SHOWN.load(Ordering::SeqCst), document.0 as isize);
        assert_eq!(ensure_host_window(HostKind::Handler), Some(document));
        owner_closed(0);
    }

    #[test]
    fn pdf_preview_isolates_out_of_process_and_detaches_cleanly_across_threads() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindow, GetWindowThreadProcessId,
            GW_CHILD, GW_OWNER, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE,
            WNDCLASSW, WS_OVERLAPPEDWINDOW,
        };

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pdf_path = std::env::temp_dir().join(format!("rf-preview-test-{}.pdf", std::process::id()));
        let tiny_pdf = b"%PDF-1.4\n1 0 obj<< /Type /Catalog /Pages 2 0 R >>endobj\n2 0 obj<< /Type /Pages /Kids [3 0 R] /Count 1 >>endobj\n3 0 obj<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>endobj\nxref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n0000000115 00000 n \ntrailer<< /Size 4 /Root 1 0 R >>\nstartxref\n190\n%%EOF\n";
        std::fs::write(&pdf_path, tiny_pdf).unwrap();

        let Some(clsid) = handler_for(&pdf_path) else {
            let _ = std::fs::remove_file(&pdf_path);
            return;
        };
        let edge_pdf_clsid = GUID::try_from("3A84F9C2-6164-485C-A7D9-4B27F8AC009E").unwrap();

        unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        // Create a real owner window on this thread (simulating the UI thread)
        let owner_hwnd = unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = w!("rustyfiles-preview-test-owner");
            let wc = WNDCLASSW { lpfnWndProc: Some(test_wndproc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WS_OVERLAPPEDWINDOW, 40, 40, 400, 300, None, None, Some(inst.into()), None).unwrap()
        };
        let owner = owner_hwnd.0 as isize;
        let epoch = begin_show(owner);
        let path_for_sta = pdf_path.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let ok = show_gen(epoch, owner, &path_for_sta, RECT { left: 60, top: 60, right: 320, bottom: 260 }, &Colors { background: 0xFFFFFF, text: 0x000000 });
            let host = SHOWN.load(Ordering::SeqCst);
            let child_pid = if host != 0 {
                unsafe {
                    GetWindow(HWND(host as *mut _), GW_CHILD).ok().filter(|c| !c.0.is_null()).map(|c| {
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(c, Some(&mut pid));
                        pid
                    })
                }
            } else {
                None
            };
            let _ = tx.send((ok, host, child_pid));
        });

        // Pump messages on the owner thread while preview_host loads on rf-preview-sta
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let (ok, host, child_pid) = loop {
            if let Ok(res) = rx.try_recv() {
                break res;
            }
            assert!(std::time::Instant::now() < deadline, "PDF preview hung across threads");
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        };

        if ok {
            assert_ne!(host, 0);
            let actual_owner = unsafe { GetWindow(HWND(host as *mut _), GW_OWNER).map(|h| h.0 as isize).unwrap_or(0) };
            assert_eq!(actual_owner, owner, "host attaches to owner once loaded");
            // Issue 2631: while the PDF is shown another program can write it anew and can put another file in its place.
            let newer = pdf_path.with_extension("new");
            std::fs::write(&newer, tiny_pdf).unwrap();
            std::fs::rename(&newer, &pdf_path).expect("the shown PDF can be replaced");
            std::fs::OpenOptions::new().write(true).truncate(true).share_mode(0).open(&pdf_path).expect("nothing holds the shown PDF");
            // Edge's surrogated PDF handler must run its child HWND out-of-process in prevhost.exe
            if clsid == edge_pdf_clsid
                && let Some(pid) = child_pid
            {
                assert_ne!(pid, std::process::id(), "Edge PDF preview handler should run out-of-process in prevhost.exe");
            }
        }

        // Detach and destroy the owner window without blocking on rf-preview-sta
        detach_from(owner);
        if host != 0 {
            let detached_owner = unsafe { GetWindow(HWND(host as *mut _), GW_OWNER).map(|h| h.0 as isize).unwrap_or(0) };
            assert_eq!(detached_owner, 0, "detach_from clears owner immediately");
        }
        unsafe {
            let _ = DestroyWindow(owner_hwnd);
        }
        // Wait for owner_closed cleanup on rf-preview-sta so the temp PDF can be removed
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let _ = done_tx.send(());
        });
        done_rx.recv_timeout(Duration::from_secs(10)).expect("preview STA finished teardown cleanly");
        let _ = std::fs::remove_file(&pdf_path);
    }

    #[test]
    fn minimized_owner_keeps_preview_host_hidden_and_restores_cleanly() {
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GW_OWNER, GetWindow, IsIconic,
            IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_MINIMIZE, SW_RESTORE, ShowWindow,
            TranslateMessage, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let pump = |ms: u64| {
            let until = std::time::Instant::now() + Duration::from_millis(ms);
            while std::time::Instant::now() < until {
                unsafe {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let run_sta = |f: Box<dyn FnOnce() + Send>| {
            let (tx, rx) = std::sync::mpsc::channel();
            crate::sta::run_preview(move |_| {
                f();
                let _ = tx.send(());
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while rx.try_recv().is_err() {
                assert!(std::time::Instant::now() < deadline, "preview STA timed out");
                pump(10);
            }
        };

        unsafe extern "system" fn owner_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        let owner_hwnd = unsafe {
            let inst = GetModuleHandleW(None).unwrap();
            let class = w!("rustyfiles-preview-minimize-test-owner");
            let wc = WNDCLASSW { lpfnWndProc: Some(owner_wndproc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
            RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                400,
                300,
                None,
                None,
                Some(inst.into()),
                None,
            )
            .unwrap()
        };
        let owner = owner_hwnd.0 as isize;
        let rect = RECT { left: 220, top: 60, right: 420, bottom: 260 };
        pump(50);

        run_sta(Box::new(move || {
            let hwnd = ensure_host_window(HostKind::Handler).expect("host window");
            HOST.with(|h| {
                if let Some(x) = h.borrow_mut().as_mut() {
                    x.owner = owner;
                }
            });
            attach_and_position(hwnd, owner, rect);
        }));
        pump(50);

        let host = HWND(SHOWN.load(Ordering::SeqCst) as *mut _);
        assert!(!host.0.is_null());
        assert!(unsafe { IsWindowVisible(host).as_bool() }, "host is visible over a shown owner");
        assert_eq!(unsafe { GetWindow(host, GW_OWNER).map(|h| h.0 as isize).unwrap_or(0) }, owner);

        // Minimize the owner window (issue 4315): Windows hides the owned host.
        unsafe {
            let _ = ShowWindow(owner_hwnd, SW_MINIMIZE);
        }
        pump(100);
        assert!(unsafe { IsIconic(owner_hwnd).as_bool() });
        assert!(!unsafe { IsWindowVisible(host).as_bool() });

        // A queued reposition / attach arriving while the owner is minimized must NOT re-show the host.
        let host_raw = host.0 as isize;
        run_sta(Box::new(move || {
            attach_and_position(HWND(host_raw as *mut _), owner, rect);
        }));
        pump(50);
        assert!(
            !unsafe { IsWindowVisible(host).as_bool() },
            "attach_and_position must never re-show the preview host over a minimized owner"
        );
        assert_eq!(SHOWN_OWNER.load(Ordering::SeqCst), 0);

        // A show_gen starting while minimized must also decline immediately without showing.
        let epoch = begin_show(owner);
        let (shown_tx, shown_rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let ok = show_gen(epoch, owner, Path::new(r"C:\nonexistent.pdf"), rect, &Colors { background: 0, text: 0 });
            let _ = shown_tx.send(ok);
        });
        assert!(!shown_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        assert!(!unsafe { IsWindowVisible(host).as_bool() });

        // Restoring the owner lets the host attach and show again.
        unsafe {
            let _ = ShowWindow(owner_hwnd, SW_RESTORE);
        }
        pump(100);
        assert!(!unsafe { IsIconic(owner_hwnd).as_bool() });
        run_sta(Box::new(move || {
            attach_and_position(HWND(host_raw as *mut _), owner, rect);
        }));
        pump(50);
        assert!(unsafe { IsWindowVisible(host).as_bool() }, "host shows again once owner is restored");
        assert_eq!(SHOWN_OWNER.load(Ordering::SeqCst), owner);

        // hide_for_owner leaves another window's preview alone, and hides its own owner's preview.
        let before_gen = GEN.load(Ordering::SeqCst);
        hide_for_owner(owner.wrapping_add(1));
        assert_eq!(GEN.load(Ordering::SeqCst), before_gen);
        assert_eq!(SHOWN_OWNER.load(Ordering::SeqCst), owner);
        hide_for_owner(owner);
        assert_ne!(GEN.load(Ordering::SeqCst), before_gen);
        assert_eq!(SHOWN_OWNER.load(Ordering::SeqCst), 0);
        run_sta(Box::new(|| {}));
        assert!(!unsafe { IsWindowVisible(host).as_bool() });

        detach_from(owner);
        unsafe {
            let _ = DestroyWindow(owner_hwnd);
        }
        run_sta(Box::new(|| {}));
    }

    /// The stream a handler reads was asked for with a plain path: past 260 characters the pane stayed empty.
    #[test]
    fn a_file_past_260_characters_is_previewed() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};

        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("rf-preview-long-{}", std::process::id()));
        let deep = base.join("a".repeat(120)).join("b".repeat(120));
        std::fs::create_dir_all(&deep).unwrap();
        let (short, long) = (base.join("a.txt"), deep.join("a.txt"));
        std::fs::write(&short, b"hello").unwrap();
        std::fs::write(&long, b"hello").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run_preview(move |_| {
            let shown = [short, long].map(|path| unsafe {
                let window = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_OVERLAPPEDWINDOW, 0, 0, 400, 300, None, None, None, None).unwrap();
                let rect = RECT { left: 0, top: 0, right: 300, bottom: 200 };
                let handler = load_from(window, &path, None, rect, &Colors { background: 0xFFFFFF, text: 0x000000 });
                let shown = handler.is_some();
                if let Some(h) = handler {
                    let _ = h.Unload();
                }
                let _ = DestroyWindow(window);
                shown
            });
            let _ = tx.send(shown);
        });
        let shown = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
        // (a PC with no text previewer shows neither)
        assert_eq!(shown[1], shown[0], "short {}, long {}", shown[0], shown[1]);
    }
}

#[cfg(test)]
mod watch_tests {
    use std::path::Path;

    /// A type whose handler hung is told apart by its extension, in any case, and only that type.
    #[test]
    fn a_hung_type_is_known_by_its_extension_in_any_case() {
        super::HUNG_TYPES.lock().unwrap().push(".rfwatchtest".into());
        assert!(super::stopped_answering(Path::new(r"C:\books\A Book.RFWATCHTEST")));
        assert!(super::handler_for(Path::new(r"C:\books\a.rfwatchtest")).is_none());
        assert!(!super::stopped_answering(Path::new(r"C:\books\a.pdf")));
        assert!(!super::stopped_answering(Path::new(r"C:\books\no extension")));
    }

    /// Issue 9033: a load that takes too long marks the type and lets the next preview go on, until it ends after all.
    #[test]
    fn a_load_that_hangs_is_gone_past() {
        use std::time::Duration;
        let (quick, slow) = (Path::new(r"C:\x\a.rfquicktest"), Path::new(r"C:\x\a.rfslowtest"));
        let (tx, rx) = std::sync::mpsc::channel();
        let left = tx.clone();
        drop(super::watch_load(u64::MAX, quick, Duration::from_secs(20), move || left.send("quick").unwrap()));
        let loading = super::watch_load(u64::MAX, slow, Duration::from_millis(50), move || tx.send("slow").unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok("slow"));
        assert!(super::stopped_answering(slow));
        assert!(!super::stopped_answering(quick));
        drop(loading);
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while super::stopped_answering(slow) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!super::stopped_answering(slow), "it was only slow");
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_err(), "nothing was left for the quick one");
    }

    /// A handler whose window stops answering (here: a window of another thread that never reads its messages) has its type marked
    /// and the shown generation ended, within the watch's two seconds and the five it waits for an answer. Takes about 7 s.
    #[test]
    #[ignore]
    fn a_handler_window_that_stops_answering_is_put_away() {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::w;
        let host = super::ensure_host_window(super::HostKind::Handler).expect("host window");
        let raw = host.0 as isize;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let child = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                w!("STATIC"),
                w!("hung"),
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                50,
                50,
                Some(windows::Win32::Foundation::HWND(raw as *mut _)),
                None,
                None,
                None,
            );
            tx.send(child.is_ok()).unwrap();
            // never reads a message again
            std::thread::sleep(std::time::Duration::from_secs(30));
        });
        assert!(rx.recv().unwrap(), "the child window was made");
        let epoch = super::GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let path = Path::new(r"C:\x\book.rfhangtest");
        super::watch_shown(epoch, host, 0x1234, path);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while !super::stopped_answering(path) && std::time::Instant::now() < until {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(super::stopped_answering(path), "the type is marked");
        assert_ne!(super::GEN.load(std::sync::atomic::Ordering::SeqCst), epoch, "the shown generation ended");
        assert_eq!(super::ABANDONED.load(std::sync::atomic::Ordering::SeqCst), 0x1234, "the handler is let go");
    }

    /// A hole is cut only where it lies on the host, and in the host's own coordinates; one beside it cuts nothing.
    #[test]
    fn a_videos_own_window_gets_the_hole_and_loses_it_again() {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, GetWindowRgn, PtInRegion, RGN_ERROR};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP};
        unsafe {
            let w = CreateWindowExW(Default::default(), windows::core::w!("STATIC"), None, WS_POPUP, 100, 200, 300, 200, None, None, None, None).unwrap();
            let rgn = CreateRectRgn(0, 0, 0, 0);
            super::set_holes_of(w.0 as isize, &[RECT { left: 150, top: 190, right: 250, bottom: 230 }]);
            let _ = GetWindowRgn(w, rgn);
            let seen = [(60, 10), (60, 40), (10, 10), (900, 900)].map(|(x, y)| PtInRegion(rgn, x, y).as_bool());
            super::set_holes_of(w.0 as isize, &[]);
            let after = GetWindowRgn(w, rgn);
            let _ = DeleteObject(rgn.into());
            let _ = DestroyWindow(w);
            assert_eq!(seen, [false, true, true, true], "only the hole is out, also when the window grows");
            assert_eq!(after, RGN_ERROR, "no region is left");
        }
    }

    #[test]
    fn holes_are_clipped_to_the_host_and_made_relative() {
        use windows::Win32::Foundation::RECT;
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let at = r(1000, 200, 1400, 800);
        // a tooltip that reaches from the toolbar into the pane's top left corner
        assert_eq!(super::holes_in(at, &[r(800, 180, 1100, 230)]), vec![r(0, 0, 100, 30)]);
        // wholly inside
        assert_eq!(super::holes_in(at, &[r(1100, 300, 1200, 330)]), vec![r(100, 100, 200, 130)]);
        // above the pane, and touching its edge only: nothing
        assert!(super::holes_in(at, &[r(1000, 150, 1100, 200), r(900, 300, 1000, 400)]).is_empty());
    }

    /// A window that is gone does not count as hung.
    #[test]
    fn a_window_that_is_gone_is_not_a_hang() {
        assert!(super::answers(windows::Win32::Foundation::HWND(0xdead_0000usize as *mut _)), "no such window: not a hang");
    }
}

#[cfg(test)]
mod lookup_tests {
    use std::collections::{HashMap, HashSet};

    use windows::core::GUID;

    use super::{HandlerLookup, HandlerReg, POWERTOYS_EDITOR, PREVIEW_HANDLER_IID, WINDOWS_HTML, lookup_handler_with, page_not_source, parse_clsid};

    const SAMPLE_CLSID: &str = "{3A84F9C2-6164-485C-A7D9-4B27F8AC009E}";

    #[derive(Default)]
    struct FakeReg {
        keys: HashSet<String>,
        defaults: HashMap<String, String>,
        values: HashMap<(String, String), String>,
        user_progid: Option<String>,
        assoc_handler: Option<String>,
    }

    impl FakeReg {
        fn add_key(&mut self, subkey: &str) {
            self.keys.insert(subkey.to_ascii_lowercase());
        }

        fn set_default(&mut self, subkey: &str, value: &str) {
            let k = subkey.to_ascii_lowercase();
            self.keys.insert(k.clone());
            self.defaults.insert(k, value.to_string());
        }

        fn set_value(&mut self, subkey: &str, name: &str, value: &str) {
            let k = subkey.to_ascii_lowercase();
            self.keys.insert(k.clone());
            self.values.insert((k, name.to_ascii_lowercase()), value.to_string());
        }
    }

    impl HandlerReg for FakeReg {
        fn hkcr_exists(&self, subkey: &str) -> bool {
            self.keys.contains(&subkey.to_ascii_lowercase())
        }

        fn hkcr_default(&self, subkey: &str) -> Option<String> {
            self.defaults.get(&subkey.to_ascii_lowercase()).cloned()
        }

        fn hkcr_value(&self, subkey: &str, name: &str) -> Option<String> {
            self.values.get(&(subkey.to_ascii_lowercase(), name.to_ascii_lowercase())).cloned()
        }

        fn user_progid(&self, _dotted_ext: &str) -> Option<String> {
            self.user_progid.clone()
        }

        fn assoc_handler(&self, _dotted_ext: &str) -> Option<String> {
            self.assoc_handler.clone()
        }
    }

    /// Issue 6544: a page is wanted, so PowerToys' code editor gives way to the handler Windows has, for HTML only.
    #[test]
    fn html_goes_to_the_handler_that_draws_the_page() {
        let editor = || HandlerLookup::Found(parse_clsid(POWERTOYS_EDITOR).unwrap());
        let windows = HandlerLookup::Found(parse_clsid(WINDOWS_HTML).unwrap());
        let mut reg = FakeReg::default();
        assert_eq!(page_not_source("html", editor(), &reg), editor(), "nothing to put in its place");
        reg.add_key(&format!("CLSID\\{WINDOWS_HTML}\\InprocServer32"));
        assert_eq!(page_not_source("html", editor(), &reg), windows);
        assert_eq!(page_not_source("htm", editor(), &reg), windows);
        assert_eq!(page_not_source("json", editor(), &reg), editor());
        let other = || HandlerLookup::Found(parse_clsid(SAMPLE_CLSID).unwrap());
        assert_eq!(page_not_source("html", other(), &reg), other(), "a handler the user installed stays");
        assert_eq!(page_not_source("html", HandlerLookup::None, &reg), HandlerLookup::None);
    }

    #[test]
    fn found_via_inproc_or_local_server() {
        let mut reg = FakeReg::default();
        reg.set_default(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        reg.add_key(&format!("CLSID\\{SAMPLE_CLSID}\\InprocServer32"));
        reg.assoc_handler = Some(SAMPLE_CLSID.into());
        let expected = GUID::try_from("3A84F9C2-6164-485C-A7D9-4B27F8AC009E").unwrap();
        assert_eq!(lookup_handler_with("PDF", &reg), HandlerLookup::Found(expected));

        let mut local = FakeReg::default();
        local.set_default(".pdf", "PDFXEdit.PDF");
        local.set_default(&format!("PDFXEdit.PDF\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        local.add_key(&format!("CLSID\\{SAMPLE_CLSID}\\LocalServer32"));
        local.assoc_handler = Some(SAMPLE_CLSID.into());
        assert_eq!(lookup_handler_with("pdf", &local), HandlerLookup::Found(expected));

        let mut wow64 = FakeReg::default();
        wow64.set_default(&format!("SystemFileAssociations\\.pdf\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        wow64.add_key(&format!("WOW6432Node\\CLSID\\{SAMPLE_CLSID}\\InprocServer32"));
        wow64.assoc_handler = Some(SAMPLE_CLSID.into());
        assert_eq!(lookup_handler_with("pdf", &wow64), HandlerLookup::Found(expected));

        // a packaged (MSIX) COM class has no HKCR\CLSID server key: not reported as broken
        let mut packaged = FakeReg::default();
        packaged.set_default(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        packaged.add_key(&format!("PackagedCom\\ClassIndex\\{SAMPLE_CLSID}"));
        packaged.assoc_handler = Some(SAMPLE_CLSID.into());
        assert_eq!(lookup_handler_with("pdf", &packaged), HandlerLookup::Found(expected));
    }

    #[test]
    fn a_valid_handler_only_the_walk_reaches_is_not_used() {
        // #2444 follow-up: .avi's ProgID carries Windows Media Player's preview handler, but the
        // association query returns none, so the built-in player must keep the file.
        let mut reg = FakeReg::default();
        reg.set_default(".avi", "WMP11.AssocFile.AVI");
        reg.set_value(".avi", "PerceivedType", "video");
        reg.set_default(&format!("WMP11.AssocFile.AVI\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        reg.add_key(&format!("CLSID\\{SAMPLE_CLSID}\\InprocServer32"));
        assert_eq!(lookup_handler_with("avi", &reg), HandlerLookup::None);
        reg.set_default(&format!("SystemFileAssociations\\video\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        assert_eq!(lookup_handler_with("avi", &reg), HandlerLookup::None);
    }

    #[test]
    fn no_handler_key_anywhere_is_not_an_error() {
        let mut reg = FakeReg::default();
        reg.set_default(".xyz", "XyzApp.File");
        reg.set_value(".xyz", "PerceivedType", "document");
        assert_eq!(lookup_handler_with("xyz", &reg), HandlerLookup::None);
    }

    #[test]
    fn empty_or_unset_shellex_key_reports_empty_key() {
        let mut unset = FakeReg::default();
        unset.add_key(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"));
        assert_eq!(lookup_handler_with("pdf", &unset), HandlerLookup::EmptyKey { ext: "pdf".into() });

        let mut empty = FakeReg::default();
        empty.set_default(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"), "   ");
        assert_eq!(lookup_handler_with("pdf", &empty), HandlerLookup::EmptyKey { ext: "pdf".into() });

        let mut via_progid = FakeReg::default();
        via_progid.user_progid = Some("PDFXEdit.PDF".into());
        via_progid.set_default(&format!("PDFXEdit.PDF\\shellex\\{PREVIEW_HANDLER_IID}"), "");
        assert_eq!(lookup_handler_with("pdf", &via_progid), HandlerLookup::EmptyKey { ext: "pdf".into() });
    }

    #[test]
    fn clsid_without_server_registration_reports_unregistered() {
        let mut missing_clsid = FakeReg::default();
        missing_clsid.set_default(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"), SAMPLE_CLSID);
        assert_eq!(
            lookup_handler_with("pdf", &missing_clsid),
            HandlerLookup::Unregistered { ext: "pdf".into(), clsid: SAMPLE_CLSID.into() }
        );

        // a bare CLSID key without a server subkey is not clearly broken: not reported
        let mut clsid_only = FakeReg::default();
        clsid_only.assoc_handler = Some(SAMPLE_CLSID.into());
        clsid_only.add_key(&format!("CLSID\\{SAMPLE_CLSID}"));
        let expected = GUID::try_from("3A84F9C2-6164-485C-A7D9-4B27F8AC009E").unwrap();
        assert_eq!(lookup_handler_with("pdf", &clsid_only), HandlerLookup::Found(expected));
    }

    #[test]
    fn malformed_clsid_string_reports_unregistered() {
        let mut reg = FakeReg::default();
        reg.set_default(&format!(".pdf\\shellex\\{PREVIEW_HANDLER_IID}"), "not-a-guid");
        assert_eq!(
            lookup_handler_with("pdf", &reg),
            HandlerLookup::Unregistered { ext: "pdf".into(), clsid: "not-a-guid".into() }
        );

        let mut half_braced = FakeReg::default();
        half_braced.assoc_handler = Some("{3A84F9C2-6164-485C-A7D9-4B27F8AC009E".into());
        assert_eq!(
            lookup_handler_with("pdf", &half_braced),
            HandlerLookup::Unregistered { ext: "pdf".into(), clsid: "{3A84F9C2-6164-485C-A7D9-4B27F8AC009E".into() }
        );
    }
}

#[cfg(test)]
mod keep_off_tests {
    use super::*;

    #[test]
    fn a_file_tried_again_is_not_loaded_for_a_moment() {
        keep_off(&[PathBuf::from(r"C:\docs\a.pdf"), PathBuf::from(r"C:\old")]);
        assert!(kept_off(Path::new(r"C:\docs\a.pdf")) && kept_off(Path::new(r"C:\old\in\b.docx")));
        assert!(!kept_off(Path::new(r"C:\docs\a.pdf.pdf")) && !kept_off(Path::new(r"C:\docs")), "another file, the folder around it");
        KEPT_OFF.lock().unwrap().as_mut().unwrap().1 -= KEEP_OFF;
        assert!(!kept_off(Path::new(r"C:\docs\a.pdf")), "over");
    }
}
