//! Type-specific file actions from Files' context menu: set as desktop background, install a
//! font (for the current user — no administrator rights, no UAC). Blocking: off the UI thread.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::AddFontResourceW;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SendMessageTimeoutW,
    SystemParametersInfoW, WM_FONTCHANGE,
};
use windows::core::PCWSTR;

use crate::wide::wide;

pub fn is_image(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "jpg" | "jpeg" | "png" | "bmp" | "gif" | "tif" | "tiff" | "webp" | "jfif" | "heic" | "avif" | "jxl")
}

pub fn is_font(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "ttf" | "otf" | "ttc" | "fon")
}

/// Executables that "Run as administrator" applies to. (Not a `.msi`: Windows gives it no such verb, see [`is_msi`].)
pub fn is_runnable(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "exe" | "bat" | "cmd" | "ps1" | "com")
}

/// Whether `p` is a shortcut to such a program: Windows runs it as administrator through the shortcut, its arguments included (issue
/// 7582). Asked while the menu is built, so the link is read on the thread that starts clicked apps, and a slow disk or an absent
/// server costs a moment and the row, not the menu.
pub fn is_program_shortcut(p: &Path) -> bool {
    // (one on a network drive is not read at all: the wait would be there at every click while the server sleeps)
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) || crate::localized::is_network(p) {
        return false;
    }
    let link = p.to_path_buf();
    crate::sta::call_launch(Duration::from_millis(250), move || leads_to_program(&link)).unwrap_or(false)
}

fn leads_to_program(link: &Path) -> bool {
    crate::shortcut::resolve(link).is_ok_and(|i| is_runnable(&i.target) && i.target.is_file())
}

/// A Windows Installer package: its verbs are install ("open"), repair and uninstall.
pub fn is_msi(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi"))
}

/// A setup information file. Windows gives it an Install verb of its own.
pub fn is_inf(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("inf"))
}

/// A disk image Windows can mount as a drive.
pub fn is_disk_image(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    matches!(e.as_str(), "iso" | "img" | "vhd" | "vhdx")
}

/// Whether Windows has this verb for the file's type as it is registered now (a `.iso` loses "mount" when another program takes
/// the type over, and Explorer's menu loses it too). Registry reads only.
pub fn has_verb(p: &Path, verb: &str) -> bool {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE, AssocQueryStringW};
    let Some(ext) = p.extension().map(|e| format!(".{}", e.to_string_lossy())) else { return false };
    let (ext, verb) = (wide(&ext), wide(verb));
    // (a verb is a command line, or a class that runs it: "mount" is the second kind)
    [ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE].into_iter().any(|what| {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: both strings end in a zero and `len` is the buffer's size in characters
        let hr = unsafe { AssocQueryStringW(ASSOCF_NONE, what, PCWSTR(ext.as_ptr()), PCWSTR(verb.as_ptr()), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
        hr == windows::Win32::Foundation::S_OK && buf[0] != 0
    })
}

/// How long `can_print` keeps its answer for a type: a program installed or removed meanwhile is seen after this.
const PRINT_FRESH: Duration = Duration::from_secs(60);

/// Whether a type can be printed, by its extension in lower case, and when that was looked up.
type PrintAnswers = HashMap<String, (Instant, bool)>;

/// Whether the file can be printed: by the program its type opens with, or by another one registered for the type. Asked on the
/// interface thread for every selected file while the menu is built, so a type is looked up once and its answer kept for a while: the
/// lookup reads the registry and checks on the disk that the programs are still there.
pub fn can_print(p: &Path) -> bool {
    static ANSWERS: LazyLock<Mutex<PrintAnswers>> = LazyLock::new(Default::default);
    let Some(ext) = p.extension() else { return false };
    let mut answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    print_answer(&mut answers, ext.to_string_lossy().to_lowercase(), Instant::now(), || has_verb(p, "print") || other_print_class(p).is_some())
}

/// The kept answer for `ext` while it is fresh, else a new one from `look_up`.
fn print_answer(answers: &mut PrintAnswers, ext: String, now: Instant, look_up: impl FnOnce() -> bool) -> bool {
    if let Some(&(at, yes)) = answers.get(&ext)
        && now.duration_since(at) < PRINT_FRESH
    {
        return yes;
    }
    let yes = look_up();
    answers.insert(ext, (now, yes));
    yes
}

/// Prints the files. Those whose own program prints go to it together, as from Explorer's menu; each of the others goes to a program
/// registered for its type that can. Call on the shell STA thread.
pub fn print(owner: windows::Win32::Foundation::HWND, files: Vec<PathBuf>, screen: (i32, i32)) -> anyhow::Result<()> {
    let (own, others): (Vec<_>, Vec<_>) = files.into_iter().partition(|p| has_verb(p, "print"));
    let mut result = Ok(());
    if !own.is_empty() {
        result = crate::ctxmenu::invoke_verb(owner, &crate::ctxmenu::ShellTarget::Items(own.into()), "print", screen);
    }
    for p in others {
        // (one file that fails does not keep the rest from the printer)
        let printed = other_print_class(&p).ok_or_else(|| anyhow::anyhow!("no program prints this type")).and_then(|class| print_as(owner, &p, &class));
        result = result.and(printed);
    }
    result
}

/// The class of a program that prints this type when the one it opens with cannot (issue 4992: browsers register no print command,
/// so a PDF that opens in one had no Print although a PDF reader was installed). The programs offered to this user come first, then
/// those of the PC. Reads the registry and looks for the programs on the disk: the interface thread asks `can_print`, which keeps
/// the answer.
fn other_print_class(p: &Path) -> Option<String> {
    use windows_registry::{CLASSES_ROOT, CURRENT_USER};
    let ext = format!(".{}", p.extension()?.to_string_lossy());
    let user = CURRENT_USER.open(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\OpenWithProgids"));
    let machine = CLASSES_ROOT.open(format!(r"{ext}\OpenWithProgids"));
    let classes = [user, machine].into_iter().flatten().flat_map(|k| k.values().into_iter().flatten().map(|(name, _)| name).collect::<Vec<_>>());
    first_that_prints(classes)
}

/// The first of these classes with a print command whose program is still on the PC (an uninstalled one can leave its class behind).
fn first_that_prints(classes: impl IntoIterator<Item = String>) -> Option<String> {
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};
    let verb = wide("print");
    classes.into_iter().filter(|c| !c.is_empty()).find(|c| {
        let class = wide(c);
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: both strings end in a zero and `len` is the buffer's size in characters
        let hr = unsafe { AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_EXECUTABLE, PCWSTR(class.as_ptr()), PCWSTR(verb.as_ptr()), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
        let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        hr == windows::Win32::Foundation::S_OK && Path::new(&String::from_utf16_lossy(&buf[..end])).is_file()
    })
}

/// Runs the print command of `class` on the file, whatever its type opens with.
fn print_as(owner: windows::Win32::Foundation::HWND, p: &Path, class: &str) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::{SEE_MASK_CLASSNAME, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    let (file, class) = (wide(p), wide(class));
    let dir = p.parent().map(wide);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC,
        hwnd: owner,
        lpVerb: windows::core::w!("print"),
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        lpClass: PCWSTR(class.as_ptr()),
        nShow: windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call; `info` is set up as the API asks.
    unsafe { ShellExecuteExW(&mut info)? };
    Ok(())
}

/// Whether the file's type has a drop handler (`shellex\DropHandler` of the class Windows opens it with, the user's choice
/// included): the shell then takes files dropped ON such a file, as Explorer does. A Python script runs with them (the Python
/// launcher's handler), a zip takes them in, a `.vbs` or `.js` gets them as arguments. Registry reads only.
pub fn has_drop_handler(p: &Path) -> bool {
    use windows::Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegOpenKeyExW};
    use windows::Win32::UI::Shell::{ASSOCF_NONE, ASSOCKEY_SHELLEXECCLASS, AssocQueryKeyW};
    let Some(ext) = p.extension().map(|e| format!(".{}", e.to_string_lossy())) else { return false };
    let ext = wide(&ext);
    // SAFETY: the string ends in a zero; every key opened here is closed before returning
    unsafe {
        let Ok(class) = AssocQueryKeyW(ASSOCF_NONE, ASSOCKEY_SHELLEXECCLASS, PCWSTR(ext.as_ptr()), PCWSTR::null()) else { return false };
        let sub = wide(r"shellex\DropHandler");
        let mut handler = HKEY::default();
        let found = RegOpenKeyExW(class, PCWSTR(sub.as_ptr()), None, KEY_READ, &mut handler).is_ok();
        if found {
            let _ = RegCloseKey(handler);
        }
        let _ = RegCloseKey(class);
        found
    }
}

/// Puts `path` on the desktop.
///
/// WHY THE REGISTRY VALUE (issue 6482): with a plain colour as the background Windows keeps `BackgroundType` at 1, and only Explorer
/// takes it back when a picture is set. With no Explorer it stayed, and the desktop went on drawing the colour over every picture chosen.
/// Before the call, as the call is what tells the desktop to read again. Slideshow and Spotlight keep theirs: those show pictures anyway,
/// and a theme's slideshow sets its own through here (`desktop::themewall`).
pub fn set_wallpaper(path: &Path) -> anyhow::Result<()> {
    let mut w = wide(path);
    let kind = windows_registry::CURRENT_USER.options().read().write().open(rf_core::desktop::wallpaper::KEY_WALLPAPERS).ok();
    let was_colour = kind.as_ref().filter(|k| plain_colour(k.get_u32(BACKGROUND_TYPE).ok()));
    if let Some(k) = was_colour {
        let _ = k.set_u32(BACKGROUND_TYPE, 0);
    }
    let set = unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(w.as_mut_ptr() as *mut _), SPIF_UPDATEINIFILE | SPIF_SENDCHANGE) };
    if set.is_err() && let Some(k) = was_colour {
        let _ = k.set_u32(BACKGROUND_TYPE, 1);
    }
    Ok(set?)
}

const BACKGROUND_TYPE: &str = "BackgroundType";

/// Whether this `BackgroundType` is a plain colour.
fn plain_colour(background_type: Option<u32>) -> bool {
    use rf_core::desktop::wallpaper::BackgroundKind;
    BackgroundKind::from_registry(background_type) == BackgroundKind::SolidColor
}

/// Installs a font for the current user: copies it into
/// `%LOCALAPPDATA%\Microsoft\Windows\Fonts` and registers it under HKCU. Running apps are told
/// by [`fonts_changed`], once after the last font. Returns the installed copy.
pub fn install_font_for_user(path: &Path) -> anyhow::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA yok"))?;
    let dir = PathBuf::from(base).join("Microsoft").join("Windows").join("Fonts");
    std::fs::create_dir_all(&dir)?;
    let name = path.file_name().ok_or_else(|| anyhow::anyhow!(crate::tr::tr("geçersiz ad")))?;
    let dest = dir.join(name);
    if !dest.exists() {
        std::fs::copy(path, &dest)?;
    }
    // registry value name: the family as Windows would show it is not known without parsing the
    // font; the file stem plus the type works (Windows reads the real names from the file)
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let kind = match path.extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref() {
        Some("otf") => "(OpenType)",
        _ => "(TrueType)",
    };
    let key = windows_registry::CURRENT_USER.create(r"Software\Microsoft\Windows NT\CurrentVersion\Fonts")?;
    key.set_string(&format!("{stem} {kind}"), dest.to_string_lossy().as_ref())?;
    let w = wide(&dest);
    unsafe {
        AddFontResourceW(PCWSTR(w.as_ptr()));
    }
    Ok(dest)
}

/// Tells running apps the fonts changed. The broadcast waits on every window, so it is sent once
/// for a whole batch and not per font (issue 5672: thousands of fonts took very long).
pub fn fonts_changed() {
    unsafe {
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_FONTCHANGE, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1000, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 6482: only a plain colour has to give way to the picture; a slideshow keeps its type (`desktop::themewall` turns it).
    #[test]
    fn only_a_plain_colour_background_gives_way_to_a_picture() {
        assert!(plain_colour(Some(1)));
        for other in [None, Some(0), Some(2), Some(3), Some(9)] {
            assert!(!plain_colour(other), "{other:?}");
        }
    }

    #[test]
    fn only_a_type_with_a_drop_handler_takes_files_dropped_on_it() {
        // (every Windows registers one for programs and batch files: they are started with the files)
        assert!(has_drop_handler(Path::new(r"C:\x\tool.exe")));
        assert!(has_drop_handler(Path::new(r"C:\x\job.BAT")));
        assert!(!has_drop_handler(Path::new(r"C:\x\notes.rf-no-such-type")));
        assert!(!has_drop_handler(Path::new(r"C:\x\no-extension")));
    }

    #[test]
    fn only_a_shortcut_to_a_program_that_is_there_is_a_program_shortcut() {
        let dir = std::env::temp_dir().join(format!("rf-lnk-admin-{}", std::process::id()));
        // (a folder may be named like a program)
        std::fs::create_dir_all(dir.join("site.com")).unwrap();
        for name in ["tool.exe", "notes.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let link = |name: &str| {
            let link = dir.join(format!("{name}.LNK"));
            crate::shortcut::create(&link, &dir.join(name)).unwrap();
            link
        };
        let (tool, notes, site) = (link("tool.exe"), link("notes.txt"), link("site.com"));
        // (without the menu's time limit, which a busy machine can pass)
        assert!(leads_to_program(&tool));
        assert!(!leads_to_program(&notes) && !leads_to_program(&site));
        assert!(!is_program_shortcut(&dir.join("tool.exe")), "the program itself is no shortcut");
        std::fs::remove_file(dir.join("tool.exe")).unwrap();
        assert!(!leads_to_program(&tool), "its program is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_inf_file_is_told_by_its_extension() {
        assert!(is_inf(Path::new("cursor.inf")));
        assert!(is_inf(Path::new("cursor.INF")));
        assert!(!is_inf(Path::new("cursor.ini")));
        assert!(!is_inf(Path::new("no-extension")));
    }

    #[test]
    fn printing_falls_back_to_the_first_program_that_can() {
        // (Windows prints a registry file with Notepad; "txtfile" lost its print command when Notepad became a Store app)
        let classes = ["", "rustyfiles-no-such-class", "exefile", "regfile"].map(String::from);
        assert_eq!(first_that_prints(classes).as_deref(), Some("regfile"));
        assert_eq!(first_that_prints(["exefile".to_string()]), None);
        assert!(!can_print(Path::new("a.rf-no-such-type")));
        assert!(!can_print(Path::new("no-extension")));
        // (what this PC answers for a PDF depends on the programs on it)
        println!("print for .pdf: own {}, other {:?}", has_verb(Path::new("a.pdf"), "print"), other_print_class(Path::new("a.pdf")));
    }

    #[test]
    fn a_type_is_asked_for_printing_once_until_its_answer_is_old() {
        let (mut kept, start) = (PrintAnswers::new(), Instant::now());
        assert!(print_answer(&mut kept, "pdf".into(), start, || true));
        // 31 more files of the type: nothing is looked up
        for _ in 0..31 {
            assert!(print_answer(&mut kept, "pdf".into(), start, || panic!("asked again")));
        }
        // a "no" is kept as well, and each type has its own answer
        assert!(!print_answer(&mut kept, "xyz".into(), start, || false));
        assert!(!print_answer(&mut kept, "xyz".into(), start, || panic!("asked again")));
        // the program was removed: seen once the answer is old
        assert!(!print_answer(&mut kept, "pdf".into(), start + PRINT_FRESH, || false));
    }

    #[test]
    fn a_verb_is_found_only_when_the_type_has_it() {
        // every Windows gives a program "run as administrator", and nothing gives it a verb of this name
        assert!(has_verb(Path::new("a.exe"), "runas"));
        assert!(!has_verb(Path::new("a.exe"), "rustyfiles-no-such-verb"));
        assert!(!has_verb(Path::new("no-extension"), "open"));
        // (what this PC answers for a disk image depends on which program owns the type)
        println!("mount for .iso: {}, .vhdx: {}", has_verb(Path::new("a.iso"), "mount"), has_verb(Path::new("a.vhdx"), "mount"));
    }
}
