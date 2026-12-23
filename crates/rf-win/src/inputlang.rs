//! The input language (keyboard layout): which ones the user has, which one the window in front is typing in, and a request to switch.
//!
//! WHY (issue 21, a user of the dock: "also i don't see language switcher icon"). Windows' taskbar shows the input language beside the
//! clock ("ENG", "TUR") and switches it on a click. With the dock in the taskbar's place nothing showed it, and a user with two
//! layouts could not tell which one a window was in.
//!
//! WHAT IS READ. The layout is a property of a THREAD: each window types in the layout of the thread that owns it, and Alt+Shift (or
//! Win+Space) changes it for the window in front. So "the current language" is the layout of the foreground window's thread, read
//! with two system calls. With a Japanese, Chinese or Korean layout the IME's mode is asked too (THE IME MODE, below). The dock looks
//! a few times a second while there is something to show: two input methods or more, or a layout that types through an IME.
//!
//! SWITCHING is from a list of the user's input methods, as on Windows 11's taskbar: each keyboard layout without an IME and each IME
//! ([`methods_of`]), and the one chosen is made the session's ([`activate_tool`]), as Windows' own list does.
//!
//! THE IME MODE (issue 453). With a Japanese, Chinese or Korean layout, Windows' taskbar also shows whether the IME is on and how it
//! types ("あ" hiragana, "A" off, "カ" katakana; "中"/"英"; "가"/"A"), and a click turns the IME on or off. With the dock in the taskbar's
//! place nothing showed it, and a user with only the Japanese layout saw no button at all (it was for two layouts or more). The mode is
//! asked of the IME's own window of the keyboard's thread (`ImmGetDefaultIMEWnd`, `WM_IME_CONTROL`), as the language bar's helpers do;
//! the question is sent with a short time limit and gives up on a window that does not answer, so a hung program costs nothing.

pub mod search;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::{GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME2, LOCALE_SLOCALIZEDDISPLAYNAME};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_INPUTLANGCHANGEREQUEST};

/// `WM_IME_CONTROL` and its requests (imm.h).
const WM_IME_CONTROL: u32 = 0x0283;
const IMC_GETCONVERSIONMODE: usize = 0x0001;
const IMC_SETCONVERSIONMODE: usize = 0x0002;
const IMC_GETOPENSTATUS: usize = 0x0005;
const IMC_SETOPENSTATUS: usize = 0x0006;
/// The conversion-mode bits that decide the symbol (imm.h).
const IME_CMODE_NATIVE: u32 = 0x0001;
const IME_CMODE_KATAKANA: u32 = 0x0002;
const IME_CMODE_FULLSHAPE: u32 = 0x0008;
/// How long the IME's window may take to answer before the question is given up (ms).
const IME_ASK_MS: u32 = 100;

/// The language families that type through an IME, from the primary language of a layout: Chinese, Japanese, Korean.
fn ime_family(lang: u16) -> Option<u16> {
    let primary = lang & 0x03FF;
    matches!(primary, 0x04 | 0x11 | 0x12).then_some(primary)
}

/// Whether a layout's language types through an IME (Japanese, Chinese, Korean).
pub fn is_ime_language(layout: isize) -> bool {
    ime_family(lang_id(layout)).is_some()
}

/// The symbol Windows' taskbar shows for an IME (pure): `open` is whether the IME is on, `conv` its conversion mode. Empty for a
/// language without an IME.
pub fn ime_symbol(lang: u16, open: bool, conv: u32) -> &'static str {
    let native = open && conv & IME_CMODE_NATIVE != 0;
    let full = conv & IME_CMODE_FULLSHAPE != 0;
    match ime_family(lang) {
        Some(0x11) => match (open, native, conv & IME_CMODE_KATAKANA != 0, full) {
            (false, ..) => "A",
            (true, true, true, true) => "カ",
            (true, true, true, false) => "ｶ",
            (true, true, false, _) => "あ",
            (true, false, _, true) => "Ａ",
            (true, false, _, false) => "A",
        },
        Some(0x12) => if native { "가" } else { "A" },
        Some(_) => if native { "中" } else { "英" },
        None => "",
    }
}

/// Sends a `WM_IME_CONTROL` request to the IME window of `focus`; `None` when there is none or it did not answer in time.
fn ime_ask(focus: HWND, request: usize, value: isize) -> Option<usize> {
    unsafe {
        let ime = ImmGetDefaultIMEWnd(focus);
        if ime.0.is_null() {
            return None;
        }
        let mut out = 0usize;
        let ok = SendMessageTimeoutW(ime, WM_IME_CONTROL, WPARAM(request), LPARAM(value), SMTO_ABORTIFHUNG | SMTO_BLOCK, IME_ASK_MS, Some(&mut out));
        (ok.0 != 0).then_some(out)
    }
}

/// The IME symbol of the keyboard's window `focus` that types in `layout`; empty when its language has no IME or the IME did not
/// answer (a program that runs as administrator, or a hung one: the indicator then shows the language's name).
fn ime_of(focus: isize, layout: isize) -> (String, Option<ImeMode>) {
    let lang = lang_id(layout);
    let Some(family) = ime_family(lang) else { return (String::new(), None) };
    let hwnd = HWND(focus as *mut _);
    let Some(open) = ime_ask(hwnd, IMC_GETOPENSTATUS, 0) else { return (String::new(), None) };
    let conv = ime_ask(hwnd, IMC_GETCONVERSIONMODE, 0).unwrap_or(0) as u32;
    // (the mode's name is a Japanese IME's; a Chinese or Korean one has its own modes)
    (ime_symbol(lang, open != 0, conv).to_string(), (family == 0x11).then(|| ime_mode(open != 0, conv)))
}

/// The input modes of a Japanese IME, as its own menu and Windows' list them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeMode {
    Hiragana,
    FullKatakana,
    FullAlpha,
    HalfKatakana,
    HalfAlpha,
    /// The IME is off: keys type as the layout has them.
    Direct,
}

impl ImeMode {
    pub const ALL: [ImeMode; 6] = [ImeMode::Hiragana, ImeMode::FullKatakana, ImeMode::FullAlpha, ImeMode::HalfKatakana, ImeMode::HalfAlpha, ImeMode::Direct];

    /// The conversion-mode bits of the mode (native, katakana, full shape); `None` for [`ImeMode::Direct`], which is the IME off.
    fn bits(self) -> Option<u32> {
        match self {
            ImeMode::Hiragana => Some(IME_CMODE_NATIVE | IME_CMODE_FULLSHAPE),
            ImeMode::FullKatakana => Some(IME_CMODE_NATIVE | IME_CMODE_KATAKANA | IME_CMODE_FULLSHAPE),
            ImeMode::FullAlpha => Some(IME_CMODE_FULLSHAPE),
            ImeMode::HalfKatakana => Some(IME_CMODE_NATIVE | IME_CMODE_KATAKANA),
            ImeMode::HalfAlpha => Some(0),
            ImeMode::Direct => None,
        }
    }
}

/// The mode of a Japanese IME from its open status and conversion mode (pure).
pub fn ime_mode(open: bool, conv: u32) -> ImeMode {
    if !open {
        return ImeMode::Direct;
    }
    let bits = conv & (IME_CMODE_NATIVE | IME_CMODE_KATAKANA | IME_CMODE_FULLSHAPE);
    ImeMode::ALL.into_iter().find(|m| m.bits() == Some(bits)).unwrap_or(if conv & IME_CMODE_NATIVE != 0 { ImeMode::Hiragana } else { ImeMode::HalfAlpha })
}

/// The conversion mode that puts an IME in `mode` from `conv`, keeping its other bits (romaji input, for one). Pure.
pub fn with_mode(conv: u32, mode: ImeMode) -> Option<u32> {
    mode.bits().map(|b| (conv & !(IME_CMODE_NATIVE | IME_CMODE_KATAKANA | IME_CMODE_FULLSHAPE)) | b)
}

/// The window with the keyboard in the window in front, when it types through a Japanese IME that answers, and the IME's mode
/// now. The dock's menu asks this at the right click, before the menu (which takes the keyboard) is in front.
pub fn japanese_ime_of_foreground() -> Option<(isize, ImeMode)> {
    let (focus, layout) = of_foreground()?;
    if ime_family(lang_id(layout)) != Some(0x11) {
        return None;
    }
    let hwnd = HWND(focus as *mut _);
    let open = ime_ask(hwnd, IMC_GETOPENSTATUS, 0)?;
    let conv = ime_ask(hwnd, IMC_GETCONVERSIONMODE, 0).unwrap_or(0) as u32;
    Some((focus, ime_mode(open != 0, conv)))
}

/// Puts the IME of the window `focus` in `mode` (on, then the conversion mode; or off for direct input). Sends with a short time
/// limit; call it off the interface thread.
pub fn set_ime_mode(focus: isize, mode: ImeMode) -> bool {
    let hwnd = HWND(focus as *mut _);
    let conv = ime_ask(hwnd, IMC_GETCONVERSIONMODE, 0).unwrap_or(0) as u32;
    match with_mode(conv, mode) {
        None => ime_ask(hwnd, IMC_SETOPENSTATUS, 0).is_some(),
        Some(new) => ime_ask(hwnd, IMC_SETOPENSTATUS, 1).is_some() && ime_ask(hwnd, IMC_SETCONVERSIONMODE, new as isize).is_some(),
    }
}

/// One of the user's IMEs (a text service and its profile for a language), as Windows' Settings lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeTool {
    /// The name Windows' Settings shows ("Microsoft IME", "Google Japanese Input", "Mozkey").
    pub name: String,
    /// The text service and its profile, as the registry writes them ("{...}"), and the language.
    pub clsid: String,
    pub profile: String,
    pub lang: u16,
    /// Its icon, as Windows' Settings and taskbar show it: the file and the index (`IconFile`, `IconIndex`).
    pub icon: Option<(std::path::PathBuf, i32)>,
    /// In the list of input methods ([`methods_of`]), a keyboard layout without an IME: its handle, and `name` the layout's name
    /// ([`layout_name`]); 0 for an IME.
    pub layout: isize,
}

/// The user's input methods as Windows 11's taskbar lists them: in the order of the layouts, a layout without an IME as itself and a
/// language that types through one as each of its IMEs (`tools`, [`ime_tools`]); such a language without an IME read stays as its
/// layout. `name_of` names a layout ([`layout_name`]). Pure.
pub fn methods_of(layouts: &[isize], tools: &[ImeTool], name_of: impl Fn(isize) -> String) -> Vec<ImeTool> {
    let mut out: Vec<ImeTool> = Vec::new();
    for &layout in layouts {
        let lang = lang_id(layout);
        let its: Vec<&ImeTool> = if is_ime_language(layout) { tools.iter().filter(|t| t.lang == lang).collect() } else { Vec::new() };
        if its.is_empty() {
            out.push(ImeTool { name: name_of(layout), clsid: String::new(), profile: String::new(), lang, icon: None, layout });
        } else if !out.iter().any(|m| m.layout == 0 && m.lang == lang) {
            out.extend(its.into_iter().cloned());
        }
    }
    out
}

/// Which of the input methods ([`methods_of`]) the window in front types with, its keyboard being in `layout`: the layout itself,
/// or the IME in use ([`active_tool`]) when its language types through one. `None` when it cannot be told.
pub fn active_method(methods: &[ImeTool], layout: isize) -> Option<usize> {
    if is_ime_language(layout) { active_tool(methods) } else { methods.iter().position(|m| m.layout == layout) }
}

/// A language by the name Windows' own list of input methods gives it: the name of the user's language it belongs to, in the user's
/// language ("日本語" for the user's "ja", "英語 (米国)" for "en-US"), so with the region only where the user's list has one; the
/// locale's name when it is in none of them, and its short name ([`code`]) when Windows has no name.
pub fn language_name(lang: u16) -> String {
    // (the user's languages are the keys of this list, each with its input methods as "0411:..." values)
    let prefix = format!("{lang:04X}:");
    let tag = windows_registry::CURRENT_USER.open(r"Control Panel\International\User Profile").ok().and_then(|p| {
        p.keys().ok()?.find(|t| p.open(t).ok().is_some_and(|k| k.values().into_iter().flatten().any(|(n, _)| n.to_uppercase().starts_with(&prefix))))
    });
    let tag = tag.or_else(|| {
        let mut name = [0u16; 85];
        let n = unsafe { LCIDToLocaleName(u32::from(lang), Some(&mut name), 0) };
        (n > 1).then(|| String::from_utf16_lossy(&name[..n as usize - 1]))
    });
    let shown = tag.and_then(|t| {
        let t = crate::wide::wide(&t);
        let mut out = [0u16; 128];
        let m = unsafe { GetLocaleInfoEx(windows::core::PCWSTR(t.as_ptr()), LOCALE_SLOCALIZEDDISPLAYNAME, Some(&mut out)) };
        (m > 1).then(|| String::from_utf16_lossy(&out[..m as usize - 1]))
    });
    shown.unwrap_or_else(|| code(lang as isize))
}

/// The keyboard layout key (`"00000409"`) in `HKLM\SYSTEM\CurrentControlSet\Control\Keyboard Layouts` for a layout handle.
fn layout_klid(layout: isize) -> Option<String> {
    let hi = ((layout as usize >> 16) & 0xFFFF) as u16;
    if hi & 0xF000 == 0xF000 {
        let base = windows_registry::LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts").ok()?;
        let id = format!("{:04x}", hi & 0x0FFF);
        base.keys().ok()?.find(|k| base.open(k).ok().and_then(|x| x.get_string("Layout Id").ok()).is_some_and(|v| v.eq_ignore_ascii_case(&id)))
    } else {
        Some(format!("0000{hi:04x}"))
    }
}

/// A keyboard layout by the name Windows' own list of input methods writes under its language ("US", "Turkish Q"): the layout's
/// display name in the registry; its language's name ([`language_name`]) when there is none.
pub fn layout_name(layout: isize) -> String {
    let base = windows_registry::LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts").ok();
    let key = layout_klid(layout).and_then(|k| base.as_ref()?.open(&k).ok());
    key.as_ref()
        .and_then(|k| k.get_string("Layout Display Name").ok())
        .and_then(|r| indirect_string(&r))
        .or_else(|| key.as_ref().and_then(|k| k.get_string("Layout Text").ok()))
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| language_name(lang_id(layout)))
}

/// The IMEs the user has turned on (Settings > Time & language > Language) for the languages that type through one (Japanese,
/// Chinese, Korean), in the user's order.
///
/// WHY A LIST: Windows' taskbar opens the menu of the IME the window in front types with, which that IME gives the taskbar from
/// inside the window's own thread, and no call from another program reaches it. The dock tells which IME is in use when it can
/// ([`active_tool`]) and otherwise offers each IME the user has. Registry reads: call it off the interface thread.
pub fn ime_tools() -> Vec<ImeTool> {
    let Ok(profiles) = windows_registry::CURRENT_USER.open(r"Control Panel\International\User Profile") else { return Vec::new() };
    let mut found: Vec<(u32, u16, String, String)> = Vec::new();
    for lang in profiles.keys().into_iter().flatten() {
        let Ok(key) = profiles.open(&lang) else { continue };
        for (name, value) in key.values().into_iter().flatten() {
            // ("0411:{text service}{profile}" = its place in the list; a keyboard layout is "0411:00000411")
            if let Some((lang, clsid, profile)) = parse_profile_entry(&name)
                && ime_family(lang).is_some()
            {
                found.push((u32::try_from(value).unwrap_or(u32::MAX), lang, clsid, profile));
            }
        }
    }
    found.sort();
    let mut tools: Vec<ImeTool> = Vec::new();
    for (_, lang, clsid, profile) in found {
        if tools.iter().any(|t| t.clsid == clsid && t.profile == profile) {
            continue;
        }
        let at = format!(r"SOFTWARE\Microsoft\CTF\TIP\{clsid}\LanguageProfile\0x{:08x}\{profile}", lang);
        let key = windows_registry::LOCAL_MACHINE.open(&at).ok();
        // (the name Windows' Settings shows, "Display Description", is the IME's own: a build of Mozc calls itself "Mozkey" there
        // while its plain "Description" still says "Mozc"; the plain one only when the other cannot be read)
        let shown = key.as_ref().and_then(|k| k.get_string("Display Description").ok()).and_then(|r| indirect_string(&r));
        let name = shown.or_else(|| key.as_ref().and_then(|k| k.get_string("Description").ok())).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| clsid.clone());
        let icon = key.as_ref().and_then(|k| k.get_string("IconFile").ok()).filter(|f| !f.trim().is_empty()).map(|f| {
            let index = key.as_ref().and_then(|k| k.get_u32("IconIndex").ok()).map_or(0, |i| i as i32);
            (std::path::PathBuf::from(crate::localized::expand_env(&f)), index)
        });
        tools.push(ImeTool { name, clsid, profile, lang, icon, layout: 0 });
    }
    tools
}

/// "0411:{text service}{profile}" → the language and the two ids; `None` for a keyboard layout ("0411:00000411") or anything else.
/// Pure.
pub fn parse_profile_entry(entry: &str) -> Option<(u16, String, String)> {
    let (lang, ids) = entry.split_once(':')?;
    let lang = u16::from_str_radix(lang, 16).ok()?;
    let (clsid, profile) = (ids.get(0..38)?, ids.get(38..)?);
    let is_id = |s: &str| s.len() == 38 && s.starts_with('{') && s.ends_with('}');
    (is_id(clsid) && is_id(profile)).then(|| (lang, clsid.to_string(), profile.to_string()))
}

/// Which of the user's IMEs is in use now: the session's ([`session_profile`]). `None` when it cannot be told: a keyboard layout
/// without an IME is in use, the session's IME is not read yet, or the user lets each app window keep its own input method.
///
/// WHY THE SESSION: with "a different input method for each app window" off (as Windows has it by default) the IME in use is the
/// session's, and a thread of the dock's own that runs the text services framework is told of every change to it, Microsoft IME
/// included. (Asked by a thread that does not run it, `GetActiveProfile` answers only for that thread; the registry's
/// `CTF\Assemblies` keeps the default IME, not the one in use.)
///
/// WHY NOT WITH THAT SETTING ON (each window then has its own IME): nothing tried tells another window's IME. The session's reading,
/// the language bar's `GetInputProcessorProfiles` for the window's thread and `GetThreadMarshalInterface` all gave the IME last
/// switched to anywhere; the IMEs' own hidden windows in the window's thread (its IME's file registered their classes) stay there
/// after a switch, so they named the wrong IME (Mozkey in a Notepad that typed with Microsoft IME); Windows' own taskbar, which
/// knows, is not running in the dock's place; asking each thread from inside, through a hook, would load the dock's code into
/// every program. A wrong IME's icon is worse than none, so the dock does not guess then.
pub fn active_tool(tools: &[ImeTool]) -> Option<usize> {
    if input_per_window() {
        return None;
    }
    let (clsid, profile) = session_profile()??;
    tool_of_profile(tools, &clsid, &profile)
}

/// The IME of `tools` with this text service and profile (pure; any case, with or without braces).
pub fn tool_of_profile(tools: &[ImeTool], clsid: &str, profile: &str) -> Option<usize> {
    let bare = |s: &str| s.trim_start_matches('{').trim_end_matches('}').to_ascii_uppercase();
    tools.iter().position(|t| bare(&t.clsid) == bare(clsid) && bare(&t.profile) == bare(profile))
}

/// Whether the user lets each app window keep its own input method (Settings > Time & language > Typing > Advanced keyboard
/// settings): then there is no one IME of the session.
fn input_per_window() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETTHREADLOCALINPUTSETTINGS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut on = windows::core::BOOL(0);
    unsafe { SystemParametersInfoW(SPI_GETTHREADLOCALINPUTSETTINGS, 0, Some(&mut on as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok() && on.as_bool()
}

/// The session's keyboard input as the dock's own text services thread was last told it: `Some(Some((text service, profile)))` for
/// an IME, `Some(None)` for a plain keyboard layout, `None` while that thread has not answered (it is started by the first call)
/// or could not run.
///
/// WHY NO IME IS LOADED HERE: the thread runs the framework with `TF_TMAE_NOACTIVATETIP`, so it is told which IME is in use without
/// that IME being started in the dock (an IME that fails would take the dock down; its settings are opened in a process of their
/// own for the same reason, [`settings_helper_main`]). Tried with four IMEs switched from another program: each change was read
/// within a reading, and none of their files was loaded in the reading process.
pub fn session_profile() -> Option<Option<(String, String)>> {
    use std::sync::{Mutex, OnceLock};
    static NOW: Mutex<Option<Option<(String, String)>>> = Mutex::new(None);
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("ime-session".into()).spawn(|| {
            if let Err(e) = watch_session_profile(|now| *NOW.lock().unwrap_or_else(|p| p.into_inner()) = Some(now)) {
                log::info!("inputlang: the session's IME cannot be read ({e}); the dock shows a keyboard for it");
            }
        });
    });
    NOW.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// The text services thread of [`session_profile`]: reads the session's keyboard input every quarter second and gives each reading
/// to `tell`. Runs for the life of the process (a reading costs next to nothing; the thread's messages are run between readings,
/// as the framework sends it its news that way).
fn watch_session_profile(tell: impl Fn(Option<(String, String)>)) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::TextServices::{CLSID_TF_InputProcessorProfiles, CLSID_TF_ThreadMgr, GUID_TFCAT_TIP_KEYBOARD, ITfInputProcessorProfileMgr, ITfThreadMgrEx, TF_INPUTPROCESSORPROFILE, TF_PROFILETYPE_INPUTPROCESSOR, TF_TMAE_NOACTIVATETIP};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let threads: ITfThreadMgrEx = CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)?;
        let mut client = 0u32;
        threads.ActivateEx(&mut client, TF_TMAE_NOACTIVATETIP)?;
        let profiles: ITfInputProcessorProfileMgr = CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let mut p = TF_INPUTPROCESSORPROFILE::default();
            if profiles.GetActiveProfile(&GUID_TFCAT_TIP_KEYBOARD, &mut p).is_ok() {
                tell((p.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR).then(|| (format!("{{{:?}}}", p.clsid), format!("{{{:?}}}", p.guidProfile))));
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

/// The user's IMEs, read again at most every few seconds (the island reads the IME in use a few times a second).
pub fn ime_tools_cached() -> Vec<ImeTool> {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, Vec<ImeTool>)>> = Mutex::new(None);
    let mut c = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((at, tools)) = c.as_ref()
        && at.elapsed() < Duration::from_secs(10)
    {
        return tools.clone();
    }
    let tools = ime_tools();
    *c = Some((Instant::now(), tools.clone()));
    tools
}

/// The helper process's argument: `rustyfiles.exe --ime-settings <text service> <language, hex> <profile>`.
pub const SETTINGS_ARG: &str = "--ime-settings";

/// The arguments that open an IME's settings in the helper process ([`settings_helper_main`]).
pub fn settings_args(tool: &ImeTool) -> Vec<String> {
    vec![SETTINGS_ARG.to_string(), tool.clsid.clone(), format!("{:04x}", tool.lang), tool.profile.clone()]
}

/// The helper process: asks the IME to show its own settings, as Windows' Settings does with "Keyboard options"
/// (`ITfFnConfigure::Show` of the IME's own object), and stays while a window of the process is open
/// (an IME may show its settings in this process). The IME is loaded HERE and not in the dock, so an IME that fails takes only this
/// process down. An IME that offers no settings that way (Meltype: its IME asks its own app, from its own menu): Windows' language
/// page. No program is guessed by its name and started instead: a name pattern can match a program the user did not mean, and one
/// in a folder the user can write to (issue 453, review).
pub fn settings_helper_main(args: &[String]) -> i32 {
    let [clsid_s, lang, profile_s] = args else { return 2 };
    let (Some(clsid), Ok(lang), Some(profile)) = (parse_guid(clsid_s), u16::from_str_radix(lang, 16), parse_guid(profile_s)) else { return 2 };
    let Err(e) = show_ime_settings(&clsid, lang, &profile) else {
        wait_for_own_windows();
        return 0;
    };
    log::warn!("ime settings: the IME did not show its settings ({e}); opening Windows' language page");
    let _ = crate::shell::open(std::path::Path::new("ms-settings:regionlanguage"));
    1
}

/// "{xxxxxxxx-...}" → the GUID.
fn parse_guid(s: &str) -> Option<windows::core::GUID> {
    windows::core::GUID::try_from(s.trim_start_matches('{').trim_end_matches('}')).ok()
}

/// The IME's own object, made here, shows its settings. (Asked through a TSF thread manager instead, the IME is not active in this
/// thread and there is no provider: TF_E_NOPROVIDER. Microsoft IME, Google Japanese Input and Mozc answer this way; an IME whose
/// object has no `ITfFnConfigure` has no settings to offer here, as in Windows' Settings.)
fn show_ime_settings(clsid: &windows::core::GUID, lang: u16, profile: &windows::core::GUID) -> windows::core::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
    use windows::Win32::UI::TextServices::ITfFnConfigure;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let configure: ITfFnConfigure = CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER)?;
        configure.Show(HWND::default(), lang, profile)
    }
}

/// Makes `tool` the IME the user types with (or the keyboard layout, for one of [`methods_of`]), as choosing it in Windows' own list
/// does: for the whole session, so the window in front types with it when it has the keyboard again (the dock's menu takes it for a
/// moment). False when Windows refused.
///
/// WHY FOR THE SESSION (`TF_IPPMF_FORSESSION`): the profile manager otherwise switches the calling thread only, which here is the
/// dock's own. Tried from a separate program (Google Japanese Input chosen while Mozkey was in use, with "a different input method
/// for each app window" off): the window typed with the one chosen. With that setting on, a window may keep its own.
/// On a thread of its own: it starts COM in a single-threaded apartment, which a worker of the dock's pool may not be.
pub fn activate_tool(tool: &ImeTool) -> bool {
    // Keyboard layouts need WM_INPUTLANGCHANGEREQUEST posted to the foreground focus window because
    // ITfInputProcessorProfileMgr::ActivateProfile from another thread does not switch it (#3481).
    let posted = if tool.layout != 0
        && let Some((hwnd, _)) = of_foreground()
    {
        unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(tool.layout)) }.is_ok()
    } else {
        false
    };
    // (a keyboard layout of the input methods' list: the layout's profile, by its handle, as Windows' own list switches to it)
    let ids = if tool.layout != 0 { Some((windows::core::GUID::zeroed(), windows::core::GUID::zeroed())) } else { parse_guid(&tool.clsid).zip(parse_guid(&tool.profile)) };
    let (Some((clsid, profile)), lang, layout) = (ids, tool.lang, tool.layout) else { return posted };
    let run = move || -> windows::core::Result<()> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::TextServices::{CLSID_TF_InputProcessorProfiles, ITfInputProcessorProfileMgr, TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE, TF_IPPMF_FORSESSION, TF_PROFILETYPE_INPUTPROCESSOR, TF_PROFILETYPE_KEYBOARDLAYOUT};
        let kind = if layout != 0 { TF_PROFILETYPE_KEYBOARDLAYOUT } else { TF_PROFILETYPE_INPUTPROCESSOR };
        unsafe {
            let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let done = CoCreateInstance::<_, ITfInputProcessorProfileMgr>(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
                .and_then(|mgr| mgr.ActivateProfile(kind, lang, &clsid, &profile, HKL(layout as *mut _), TF_IPPMF_FORSESSION | TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE));
            if started {
                CoUninitialize();
            }
            done
        }
    };
    match std::thread::spawn(run).join() {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            if !posted {
                log::info!("inputlang: {} was not made the IME in use: {e}", tool.name);
            }
            posted
        }
        Err(_) => posted,
    }
}

/// Runs this thread's messages while a window of this process is shown (an IME's settings dialog in this process), and a moment
/// after the IME started a program of its own.
fn wait_for_own_windows() {
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, EnumWindows, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
    use windows::core::BOOL;
    unsafe extern "system" fn ours(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() && unsafe { IsWindowVisible(hwnd) }.as_bool() {
            unsafe { *(found.0 as *mut bool) = true };
            return BOOL(0);
        }
        BOOL(1)
    }
    let began = std::time::Instant::now();
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let mut found = false;
        unsafe {
            let _ = EnumWindows(Some(ours), LPARAM(&mut found as *mut bool as isize));
        }
        if !found && began.elapsed() > std::time::Duration::from_secs(2) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A resource string reference (`@file,-id`) as text in the user's language, by the shell's own loader; a plain value as it is.
fn indirect_string(reference: &str) -> Option<String> {
    use windows::Win32::UI::Shell::SHLoadIndirectString;
    if !reference.starts_with('@') {
        return Some(reference.to_string()).filter(|s| !s.trim().is_empty());
    }
    let from = crate::wide::wide(reference);
    let mut buf = [0u16; 260];
    unsafe { SHLoadIndirectString(windows::core::PCWSTR(from.as_ptr()), &mut buf, None).ok()? };
    Some(crate::wide::from_wide(&buf)).filter(|s| !s.trim().is_empty())
}

/// What a click on the IME's symbol changes (pure): a Japanese IME is turned on or off (あ ↔ A); a Chinese or Korean IME stays on and
/// goes between its own letters and the Latin ones (中 ↔ 英, 가 ↔ A), as a click on Windows' own symbol does, since those IMEs are
/// used on and switched inside. `(open, conversion mode)` after the click, from the ones before it.
pub fn toggled(lang: u16, open: bool, conv: u32) -> (bool, u32) {
    match ime_family(lang) {
        Some(0x11) | None => (!open, conv),
        Some(_) if !open => (true, conv | IME_CMODE_NATIVE),
        Some(_) => (true, conv ^ IME_CMODE_NATIVE),
    }
}

/// The click on the IME's symbol for the window with the keyboard in the window in front ([`toggled`]). `false` when that window
/// types in a language without an IME, or its IME did not take the request. Sends with a short time limit; call it off the
/// interface thread.
pub fn toggle_foreground_ime() -> bool {
    let Some((focus, layout)) = of_foreground() else { return false };
    let lang = lang_id(layout);
    if ime_family(lang).is_none() {
        return false;
    }
    let hwnd = HWND(focus as *mut _);
    let Some(open) = ime_ask(hwnd, IMC_GETOPENSTATUS, 0) else { return false };
    let conv = ime_ask(hwnd, IMC_GETCONVERSIONMODE, 0).unwrap_or(0) as u32;
    let (open_after, conv_after) = toggled(lang, open != 0, conv);
    let opened = open_after == (open != 0) || ime_ask(hwnd, IMC_SETOPENSTATUS, isize::from(open_after)).is_some();
    opened && (conv_after == conv || ime_ask(hwnd, IMC_SETCONVERSIONMODE, conv_after as isize).is_some())
}

/// The language part of a layout handle (its low word).
pub fn lang_id(layout: isize) -> u16 {
    (layout as usize & 0xFFFF) as u16
}

/// "0409:00000409" → the language and the 8-hex keyboard layout id; `None` for IMEs or metadata values. Pure.
fn parse_keyboard_entry(entry: &str) -> Option<(u16, String)> {
    let (lang, klid) = entry.split_once(':')?;
    let lang = u16::from_str_radix(lang, 16).ok()?;
    (klid.len() == 8 && klid.bytes().all(|b| b.is_ascii_hexdigit())).then(|| (lang, klid.to_ascii_lowercase()))
}

/// The keyboard `(lang, klid)` pairs and IME languages registered in `User Profile`.
fn installed_profile_entries() -> (Vec<(u16, String)>, Vec<u16>) {
    let Ok(profiles) = windows_registry::CURRENT_USER.open(r"Control Panel\International\User Profile") else {
        return (Vec::new(), Vec::new());
    };
    let mut klids = Vec::new();
    let mut ime_langs = Vec::new();
    for lang in profiles.keys().into_iter().flatten() {
        let Ok(key) = profiles.open(&lang) else { continue };
        for (name, _) in key.values().into_iter().flatten() {
            if let Some(pair) = parse_keyboard_entry(&name) {
                klids.push(pair);
            } else if let Some((l, _, _)) = parse_profile_entry(&name)
                && !ime_langs.contains(&l)
            {
                ime_langs.push(l);
            }
        }
    }
    (klids, ime_langs)
}

/// Drops transient/mixed HKLs returned by `GetKeyboardLayoutList` (e.g. EN language + PT layout) that are
/// not actually installed in the user's language profile (#3481). Pure.
fn filter_installed_layouts(list: Vec<isize>, installed_klids: &[(u16, String)], ime_langs: &[u16], klid_of: impl Fn(isize) -> Option<String>) -> Vec<isize> {
    if installed_klids.is_empty() && ime_langs.is_empty() {
        return list;
    }
    list.into_iter()
        .filter(|&layout| {
            let lang = lang_id(layout);
            (is_ime_language(layout) && ime_langs.contains(&lang))
                || klid_of(layout).is_some_and(|klid| installed_klids.iter().any(|(l, k)| *l == lang && k.eq_ignore_ascii_case(&klid)))
        })
        .collect()
}

/// The layouts the user has installed, in the system's order.
pub fn layouts() -> Vec<isize> {
    let raw = unsafe {
        let n = GetKeyboardLayoutList(None);
        if n <= 0 {
            return Vec::new();
        }
        let mut list = vec![HKL::default(); n as usize];
        let got = GetKeyboardLayoutList(Some(&mut list));
        list.truncate(got.max(0) as usize);
        list.into_iter().map(|h| h.0 as isize).collect()
    };
    let (klids, ime_langs) = installed_profile_entries();
    filter_installed_layouts(raw, &klids, &ime_langs, layout_klid)
}

/// The window that has the keyboard in the window in front, and the layout ITS thread types in. `None` when no window is in front for
/// the moment.
///
/// WHY THE KEYBOARD'S WINDOW (issue 138: the indicator showed another language than Windows' own, and "sometimes when you click the
/// language button, it switches language but does not update the name"). The window in front is not always the one that types: a
/// Store app's frame (`ApplicationFrameWindow`) belongs to a thread of the frame host, and a program may type in a window of another
/// thread. Its layout was read, and the request was posted, to the frame's thread, which neither showed nor took the real language.
/// `GetGUIThreadInfo` names the window with the keyboard focus, as Windows' indicator follows it.
pub fn of_foreground() -> Option<(isize, isize)> {
    use windows::Win32::UI::WindowsAndMessaging::{GUITHREADINFO, GetGUIThreadInfo};
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let fg_tid = GetWindowThreadProcessId(fg, None);
        if fg_tid == 0 {
            return None;
        }
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let focus = if GetGUIThreadInfo(fg_tid, &mut info).is_ok() && !info.hwndFocus.0.is_null() { info.hwndFocus } else { fg };
        let tid = match GetWindowThreadProcessId(focus, None) {
            0 => fg_tid,
            t => t,
        };
        let hkl = GetKeyboardLayout(tid);
        (!hkl.0.is_null()).then_some((focus.0 as isize, hkl.0 as isize))
    }
}

/// The short name Windows' own indicator writes for a layout's language: the three letters of ISO 639-2 in capitals ("ENG", "TUR",
/// "DEU"). When Windows has no such name for the language, the first letters of its locale name ("EN"); never empty for a layout
/// that names a language.
pub fn code(layout: isize) -> String {
    let lang = lang_id(layout);
    if lang == 0 {
        return String::new();
    }
    let mut name = [0u16; 85];
    let n = unsafe { LCIDToLocaleName(u32::from(lang), Some(&mut name), 0) };
    if n <= 1 {
        return String::new();
    }
    let mut out = [0u16; 16];
    let m = unsafe { GetLocaleInfoEx(windows::core::PCWSTR(name.as_ptr()), LOCALE_SISO639LANGNAME2, Some(&mut out)) };
    let three = if m > 1 { String::from_utf16_lossy(&out[..m as usize - 1]) } else { String::new() };
    short_code(&three, &String::from_utf16_lossy(&name[..n as usize - 1]))
}

/// [`code`] from what Windows said (pure): the ISO name when there is one, else the language part of the locale name.
pub fn short_code(iso3: &str, locale_name: &str) -> String {
    let iso = iso3.trim();
    let text = if iso.is_empty() { locale_name.split(['-', '_']).next().unwrap_or("").trim() } else { iso };
    text.chars().take(3).collect::<String>().to_uppercase()
}

/// What the indicator shows now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Current {
    /// How many layouts the user has.
    pub layouts: usize,
    /// How many input methods the user has ([`methods_of`]): the button that lists them is for two or more, as on Windows'
    /// taskbar.
    pub methods: usize,
    /// The window in front types in a layout whose language types through an IME: the input methods' button shows the IME in use
    /// ([`Current::tool`]) instead of the language's short name.
    pub ime_layout: bool,
    /// No window has the keyboard in front (the desktop was clicked): Windows' taskbar then shows the IME's mode as "×".
    pub no_window: bool,
    /// The short name of the layout the window in front types in; empty when there is no window in front or no name.
    pub code: String,
    /// One of the user's layouts types through an IME (Japanese, Chinese, Korean): the indicator is there even with one layout.
    pub has_ime: bool,
    /// The IME's symbol for the window in front ("あ", "A", "中"); empty when its layout has no IME or the IME did not answer.
    pub ime: String,
    /// A Japanese IME's mode for the window in front, by which the symbol's tip names it; `None` for another IME or none.
    pub mode: Option<ImeMode>,
    /// The IME the window in front types with, when it can be told ([`active_tool`]): its name and icon. `None` otherwise.
    pub tool: Option<ImeTool>,
}

impl Current {
    /// Whether there is something to show, so the window in front is read: two input methods or more (their button), or a layout
    /// with an IME (the IME's mode).
    pub fn shown(&self) -> bool {
        self.languages() || self.has_ime
    }

    /// Whether the input methods' button (the input language's) is shown: there is another input method to switch to.
    pub fn languages(&self) -> bool {
        self.methods >= 2
    }
}

/// Reads [`Current`]. A few system calls; the IME's mode is asked with a short time limit (`IME_ASK_MS`), so call it off the
/// interface thread.
pub fn current() -> Current {
    let list = layouts();
    let has_ime = list.iter().any(|l| is_ime_language(*l));
    let methods = if has_ime { methods_of(&list, &ime_tools_cached(), |_| String::new()).len() } else { list.len() };
    let mut now = Current { layouts: list.len(), methods, has_ime, ..Default::default() };
    let front = if now.shown() { of_foreground() } else { None };
    now.no_window = now.shown() && front.is_none();
    if let Some((focus, layout)) = front {
        now.code = code(layout);
        (now.ime, now.mode) = ime_of(focus, layout);
        now.ime_layout = is_ime_language(layout);
        // (also while the IME is off or does not answer: Windows' button still shows the IME in use then)
        if now.ime_layout {
            let tools = ime_tools_cached();
            now.tool = active_tool(&tools).and_then(|i| tools.into_iter().nth(i));
        }
    }
    now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_language_is_the_low_word_of_the_layout() {
        // Turkish Q: 0x041F041F; US English with the Turkish F layout loaded for it: 0xF0140409 (sign-extended on 64 bit)
        assert_eq!(lang_id(0x041F_041F), 0x041F);
        assert_eq!(lang_id(0xFFFF_FFFF_F014_0409_u64 as isize), 0x0409);
        assert_eq!(lang_id(0), 0);
    }

    #[test]
    fn the_short_name_is_three_capitals_and_falls_back_to_the_locale() {
        assert_eq!(short_code("eng", "en-US"), "ENG");
        assert_eq!(short_code("tur", "tr-TR"), "TUR");
        assert_eq!(short_code("", "tr-TR"), "TR");
        assert_eq!(short_code("  ", "sr-Cyrl-RS"), "SR");
        assert_eq!(short_code("", ""), "");
        assert_eq!(short_code("longer", "x"), "LON", "never wider than the button");
    }

    #[test]
    fn the_input_methods_are_the_layouts_with_each_ime_in_its_languages_place() {
        let (ja, en, tr) = (0x0411_0411, 0x0409_0409, 0x041F_041F);
        let ime = |name: &str, lang: u16| ImeTool { name: name.into(), clsid: format!("{{{name}}}"), profile: String::new(), lang, icon: None, layout: 0 };
        let tools = [ime("Mozkey", 0x0411), ime("Google", 0x0411), ime("Korean", 0x0412)];
        let names = |l: &[ImeTool]| l.iter().map(|m| m.name.clone()).collect::<Vec<_>>();
        let named = |l: isize| format!("{l:x}");
        // (Windows 11's own list with the four Japanese IMEs and US English: the IMEs, then "ENG")
        assert_eq!(names(&methods_of(&[ja, en], &tools, named)), ["Mozkey", "Google", "4090409"]);
        assert_eq!(names(&methods_of(&[tr, ja], &tools, named)), ["41f041f", "Mozkey", "Google"]);
        // (without an IME, as before the IMEs were listed: one row a layout, so two layouts are two input methods and the button shows)
        assert_eq!(names(&methods_of(&[tr, en], &[], named)), ["41f041f", "4090409"]);
        assert_eq!(methods_of(&[tr, en], &tools, named).len(), 2, "IMEs of languages the user has no layout of are not counted");
        assert_eq!(methods_of(&[tr], &tools, named).len(), 1, "one layout: nothing to switch to");
        assert_eq!(methods_of(&[ja], &tools, named).len(), 2, "two IMEs of one language: something to switch to");
        assert_eq!(names(&methods_of(&[ja], &[], named)), ["4110411"], "no IME read: the layout stands for its language");
        assert_eq!(names(&methods_of(&[ja, 0xE001_0411_u32 as isize], &tools, named)), ["Mozkey", "Google"], "a language's IMEs once");
        let list = methods_of(&[ja, en], &tools, named);
        assert_eq!((list[2].layout, list[0].layout), (en, 0));
        assert_eq!(active_method(&list, en), Some(2), "a keyboard in front: its own row");
        assert_eq!(active_method(&list, tr), None);
    }

    /// On the PC the tests run on: the list is read, every layout in it has a short name, and reading the indicator does not fail
    /// whatever is in front.
    #[test]
    fn the_real_layouts_have_names() {
        let list = layouts();
        assert!(!list.is_empty(), "a Windows session has at least one layout");
        for l in &list {
            let c = code(*l);
            assert!((2..=3).contains(&c.chars().count()) && c == c.to_uppercase(), "{l:#x}: {c:?}");
        }
        let now = current();
        assert_eq!(now.layouts, list.len());
        assert!(now.code.chars().count() <= 3);
        assert!(now.shown() || now.code.is_empty(), "with one layout without an IME there is nothing to show");
        assert!(now.ime.is_empty() || now.has_ime);
    }

    #[test]
    fn the_ime_symbol_is_the_one_windows_shows() {
        let (ja, ko, zh_cn, zh_tw, en) = (0x0411, 0x0412, 0x0804, 0x0404, 0x0409);
        // (MS-IME's usual modes: hiragana is native + full shape; katakana adds the katakana bit)
        assert_eq!(ime_symbol(ja, false, 0x09), "A", "IME off");
        assert_eq!(ime_symbol(ja, true, 0x09), "あ");
        assert_eq!(ime_symbol(ja, true, 0x0B), "カ");
        assert_eq!(ime_symbol(ja, true, 0x03), "ｶ");
        assert_eq!(ime_symbol(ja, true, 0x08), "Ａ");
        assert_eq!(ime_symbol(ja, true, 0x00), "A");
        assert_eq!(ime_symbol(ko, true, 0x01), "가");
        assert_eq!(ime_symbol(ko, false, 0x01), "A");
        assert_eq!(ime_symbol(zh_cn, true, 0x01), "中");
        assert_eq!(ime_symbol(zh_tw, true, 0x00), "英");
        assert_eq!(ime_symbol(en, true, 0x01), "", "no IME for English");
        assert!(is_ime_language(0xE001_0411_u32 as isize) && !is_ime_language(0x0409_0409));
    }

    #[test]
    fn the_japanese_modes_read_and_set_keep_the_other_bits() {
        assert_eq!(ime_mode(false, 0x19), ImeMode::Direct);
        assert_eq!(ime_mode(true, 0x19), ImeMode::Hiragana, "romaji (0x10) is not a mode of its own");
        assert_eq!(ime_mode(true, 0x0B), ImeMode::FullKatakana);
        assert_eq!(ime_mode(true, 0x08), ImeMode::FullAlpha);
        assert_eq!(ime_mode(true, 0x03), ImeMode::HalfKatakana);
        assert_eq!(ime_mode(true, 0x00), ImeMode::HalfAlpha);
        for m in ImeMode::ALL {
            match with_mode(0x19, m) {
                Some(c) => {
                    assert_eq!(ime_mode(true, c), m, "{m:?} round trip");
                    assert_eq!(c & 0x10, 0x10, "{m:?} keeps romaji input");
                }
                None => assert_eq!(m, ImeMode::Direct),
            }
        }
    }

    #[test]
    fn a_click_turns_a_japanese_ime_off_and_switches_chinese_and_korean_inside() {
        let (ja, ko, zh) = (0x0411, 0x0412, 0x0804);
        assert_eq!(toggled(ja, true, 0x19), (false, 0x19), "あ → A: the IME off");
        assert_eq!(toggled(ja, false, 0x19), (true, 0x19));
        assert_eq!(toggled(ko, true, 0x01), (true, 0x00), "가 → A: still on");
        assert_eq!(toggled(ko, true, 0x00), (true, 0x01));
        assert_eq!(toggled(zh, true, 0x09), (true, 0x08), "中 → 英, keeping full shape");
        assert_eq!(toggled(zh, false, 0x00), (true, 0x01), "an IME that was off: on, in its own letters");
        for (l, o, c) in [(ko, true, 0x01), (zh, true, 0x00), (zh, false, 0x08)] {
            let (o2, c2) = toggled(l, o, c);
            assert_ne!(ime_symbol(l, o, c), ime_symbol(l, o2, c2), "{l:#x}: the symbol changes");
        }
    }

    #[test]
    fn the_sessions_ime_is_found_by_its_text_service_and_profile() {
        let tool = |c: &str, p: &str| ImeTool { name: String::new(), clsid: c.into(), profile: p.into(), lang: 0x0411, icon: None, layout: 0 };
        let tools = [tool("{10A67BC8-22FA-4A59-90DC-2546652C56BF}", "{186F700C-71CF-43FE-A00E-AACB1D9E6D3D}"), tool("{03B5835F-F03C-411B-9CE2-AA23E1171E36}", "{A76C93D9-5523-4E90-AAFA-4DB112F9AC76}")];
        assert_eq!(tool_of_profile(&tools, "{03b5835f-f03c-411b-9ce2-aa23e1171e36}", "{A76C93D9-5523-4E90-AAFA-4DB112F9AC76}"), Some(1), "any case");
        assert_eq!(tool_of_profile(&tools, "10A67BC8-22FA-4A59-90DC-2546652C56BF", "186F700C-71CF-43FE-A00E-AACB1D9E6D3D"), Some(0), "without braces");
        assert_eq!(tool_of_profile(&tools, "{10A67BC8-22FA-4A59-90DC-2546652C56BF}", "{A76C93D9-5523-4E90-AAFA-4DB112F9AC76}"), None, "another profile of the same IME");
    }

    #[test]
    fn the_ime_entries_of_the_users_language_list() {
        assert_eq!(
            parse_profile_entry("0411:{10A67BC8-22FA-4A59-90DC-2546652C56BF}{186F700C-71CF-43FE-A00E-AACB1D9E6D3D}"),
            Some((0x0411, "{10A67BC8-22FA-4A59-90DC-2546652C56BF}".to_string(), "{186F700C-71CF-43FE-A00E-AACB1D9E6D3D}".to_string()))
        );
        assert_eq!(parse_profile_entry("0411:00000411"), None, "a keyboard layout, not an IME");
        assert_eq!(parse_profile_entry("CachedLanguageName"), None);
        assert_eq!(parse_profile_entry("0411:{10A67BC8-22FA-4A59-90DC-2546652C56BF}"), None, "no profile");
        let t = ImeTool { name: "Mozkey".into(), clsid: "{A}".into(), profile: "{B}".into(), lang: 0x0411, icon: None, layout: 0 };
        assert_eq!(settings_args(&t), ["--ime-settings", "{A}", "0411", "{B}"]);
        assert_eq!(parse_guid("{10A67BC8-22FA-4A59-90DC-2546652C56BF}"), Some(windows::core::GUID::from_u128(0x10a67bc8_22fa_4a59_90dc_2546652c56bf)));
    }

    #[test]
    fn one_input_method_with_an_ime_is_read_but_has_nothing_to_switch_to() {
        let ja = Current { layouts: 1, methods: 1, code: "JPN".into(), has_ime: true, ime: "あ".into(), mode: Some(ImeMode::Hiragana), ime_layout: true, no_window: false, tool: None };
        assert!(ja.shown() && !ja.languages());
        assert!(Current { methods: 2, ..ja.clone() }.languages(), "two IMEs of one layout: something to switch to");
        assert!(!Current { layouts: 1, methods: 1, ..Default::default() }.shown());
    }

    #[test]
    fn transient_mixed_layouts_not_in_user_profile_are_filtered() {
        assert_eq!(parse_keyboard_entry("0409:00000409"), Some((0x0409, "00000409".into())));
        assert_eq!(parse_keyboard_entry("0411:{10A67BC8-22FA-4A59-90DC-2546652C56BF}{186F700C-71CF-43FE-A00E-AACB1D9E6D3D}"), None);
        // System has EN+EN (0x04090409), PT+PT (0x08160816), and a ghost mixed EN+PT (0x08160409)
        let raw = vec![0x0409_0409, 0x0816_0816, 0x0816_0409];
        let installed = vec![(0x0409, "00000409".into()), (0x0816, "00000816".into())];
        let klid_of = |l: isize| Some(format!("0000{:04x}", ((l as usize >> 16) & 0xFFFF) as u16));
        assert_eq!(filter_installed_layouts(raw, &installed, &[], klid_of), vec![0x0409_0409, 0x0816_0816]);
    }
}

#[cfg(test)]
mod manual {
    /// The keyboard's window in the window in front and its language, as the dock reads them (nothing is switched).
    #[test]
    #[ignore]
    fn manual_read_the_language_of_the_window_in_front() {
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize;
        let got = super::of_foreground();
        println!("front {fg:#x}, keyboard's window and layout {got:x?}, code {:?}, layouts {}", got.map(|(_, l)| super::code(l)), super::layouts().len());
        assert!(got.is_some_and(|(_, l)| !super::code(l).is_empty()));
    }

    /// The IMEs of this PC whose settings the dock's menu offers.
    #[test]
    #[ignore]
    fn manual_list_the_ime_tools() {
        for t in super::ime_tools() {
            println!("{:<28} {:?} icon {:?}", t.name, super::settings_args(&t), t.icon);
        }
    }
}
