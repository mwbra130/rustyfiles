//! RAR creation through an installed WinRAR (Windows) or RARLAB's `rar` (macOS, Linux).
//!
//! RAR is a proprietary format: the encoder only exists inside WinRAR's console tool
//! `Rar.exe` (on other systems the same tool ships as `rar`). Without it there is no RAR
//! creation ([`rar_exe`] returns `None`).
//!
//! Security note: the password is handed to `Rar.exe` as a `-hp<password>` argument (the only
//! non-interactive way it offers), so it is visible in the process list of the same user
//! session while the child runs. The child is never started through a shell.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
#[cfg(windows)]
use windows::Win32::Foundation::ERROR_SUCCESS;
#[cfg(windows)]
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_SAM_FLAGS, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

use super::{Cancelled, CompressCtx, CompressStats, Progress, collect, has_misread, misread};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a `REG_SZ` / `REG_EXPAND_SZ` value under HKLM (`None` name = the key's default value).
#[cfg(windows)]
fn reg_string(subkey: &str, value: Option<&str>, view: REG_SAM_FLAGS) -> Option<String> {
    unsafe {
        let sub = wide(subkey);
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(sub.as_ptr()), None, KEY_QUERY_VALUE | view, &mut key)
            != ERROR_SUCCESS
        {
            return None;
        }
        let name = value.map(wide);
        let name_ptr = name.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null());
        let mut size = 0u32;
        let mut out = None;
        if RegQueryValueExW(key, name_ptr, None, None, None, Some(&mut size)) == ERROR_SUCCESS && size >= 2 {
            let mut buf = vec![0u16; size as usize / 2 + 1];
            let mut got = size;
            if RegQueryValueExW(key, name_ptr, None, None, Some(buf.as_mut_ptr().cast()), Some(&mut got))
                == ERROR_SUCCESS
            {
                let n = (got as usize / 2).min(buf.len());
                let s = String::from_utf16_lossy(&buf[..n]);
                let s = s.trim_end_matches('\0').trim().trim_matches('"').to_string();
                if !s.is_empty() {
                    out = Some(s);
                }
            }
        }
        let _ = RegCloseKey(key);
        out
    }
}

/// `Rar.exe` candidates in lookup order (existence is checked by the caller).
#[cfg(windows)]
fn candidates() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_exe = |exe: Option<String>| {
        if let Some(p) = exe.and_then(|e| Path::new(&e).parent().map(Path::to_path_buf)) {
            dirs.push(p);
        }
    };
    for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
        push_exe(reg_string(r"SOFTWARE\WinRAR", Some("exe64"), view));
        push_exe(reg_string(r"SOFTWARE\WinRAR", Some("exe32"), view));
        push_exe(reg_string(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\WinRAR.exe", None, view));
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(var) {
            dirs.push(Path::new(&pf).join("WinRAR"));
        }
    }
    dirs.into_iter().map(|d| d.join("Rar.exe")).collect()
}

/// `rar` candidates in lookup order: `PATH`, then where Homebrew and the RARLAB tarball put it
/// (a GUI app's `PATH` is only `/usr/bin:/bin:/usr/sbin:/sbin`, so those are listed by hand).
#[cfg(not(windows))]
fn candidates() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/rar", "/opt/local/bin"] {
        dirs.push(PathBuf::from(d));
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(Path::new(&home).join("bin"));
    }
    dirs.into_iter().map(|d| d.join("rar")).collect()
}

/// Path of WinRAR's `Rar.exe`, or `None` when WinRAR is not installed (RAR creation is then
/// unavailable).
pub fn rar_exe() -> Option<PathBuf> {
    candidates().into_iter().find(|p| p.is_file())
}

/// `Rar.exe` compression method for a 0-9 UI level: 0 -> `-m0` (store) ... 9 -> `-m5`.
fn method(level: u32) -> u32 {
    level.min(9).div_ceil(2)
}

/// Arguments (without the program) of `Rar.exe a -ep1 -r -idcdn -y -m<n> [-hp<pw>] -- dest sources...`.
/// `-idcdn` leaves out the copyright line, "Done" and the file names, so what it prints is the percentage (issue 5106).
/// `-hp` encrypts file data and names. Every item is a separate argv entry.
fn rar_args(sources: &[PathBuf], dest: &Path, level: u32, password: Option<&str>) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["a", "-ep1", "-r", "-idcdn", "-y"].iter().map(OsString::from).collect();
    a.push(format!("-m{}", method(level)).into());
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        a.push(format!("-hp{pw}").into());
    }
    a.push("--".into());
    a.push(dest.as_os_str().to_owned());
    a.extend(sources.iter().map(|s| s.as_os_str().to_owned()));
    a
}

/// Turkish message for a `Rar.exe` exit code.
fn exit_message(code: i32) -> &'static str {
    match code {
        2 => crate::tr::tr("RAR oluşturulamadı (ölümcül hata)"),
        3 => crate::tr::tr("RAR oluşturulamadı (CRC hatası)"),
        4 => crate::tr::tr("RAR arşivi kilitli"),
        5 => crate::tr::tr("RAR dosyasına yazılamadı (disk dolu olabilir)"),
        6 => crate::tr::tr("Kaynak dosya açılamadı"),
        7 => crate::tr::tr("RAR komut satırı hatası"),
        8 => crate::tr::tr("RAR için yeterli bellek yok"),
        9 => crate::tr::tr("RAR dosyası oluşturulamadı"),
        10 => crate::tr::tr("Eklenecek dosya bulunamadı"),
        11 => crate::tr::tr("RAR parolası yanlış"),
        255 => crate::tr::tr("İşlem kullanıcı tarafından durduruldu"),
        _ => crate::tr::tr("RAR oluşturulamadı"),
    }
}

/// Creates a RAR archive with WinRAR's `Rar.exe`. `level` 0-9 maps to `-m0`..`-m5`. Never
/// overwrites `dest` ("Dosya zaten var"). `cancelled` is polled every ~100 ms; on cancel the
/// child is killed, the partial `dest` deleted and [`Cancelled`] returned. While the child
/// works the progress follows the percentage it prints (issues 4437 and 5106). Fails with
/// "WinRAR bulunamadı" when WinRAR is not installed.
pub fn compress_rar(
    sources: &[PathBuf],
    dest: &Path,
    level: u32,
    password: Option<&str>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<CompressStats> {
    let exe = rar_exe().context(crate::tr::tr("WinRAR bulunamadı"))?;
    run_rar(&exe, sources, dest, level, password, progress, cancelled)
}

/// How far a running RAR creation reads as done. `Rar.exe` says how much of the sources it has read, in percent. The size of the
/// archive is no measure of that: files that compress well leave it far behind, and the card stood at 2% when the work was over
/// (issue 5106). It only stands in while there is no percentage. It never reads as the whole total before the child has finished,
/// and it never steps back.
fn progress_done(percent: Option<u64>, archive_len: u64, total: u64, previous: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    let done = percent.map_or(archive_len, |p| (total as u128 * p as u128 / 100) as u64);
    done.min(total - 1).max(previous)
}

/// The percentage at the end of `out`, which ends with a `%`. `Rar.exe` goes back over the last one with backspaces and writes three
/// characters; a `%` in the archive's own name, printed before them, has no backspace there.
fn percent_at_end(out: &[u8]) -> Option<u64> {
    let [.., 8, a, b, c, b'%'] = out else { return None };
    std::str::from_utf8(&[*a, *b, *c]).ok()?.trim().parse().ok().filter(|p| *p <= 100)
}

/// Sends every percentage `Rar.exe` prints, until it closes its output.
fn read_percents(out: impl Read, percents: mpsc::Sender<u64>) {
    let mut out = BufReader::new(out);
    let mut buf = Vec::new();
    while out.read_until(b'%', &mut buf).is_ok_and(|n| n > 0) {
        if let Some(p) = percent_at_end(&buf) {
            let _ = percents.send(p);
        }
        buf.clear();
    }
}

/// The name `Rar.exe` writes the archive under, in the folder it is for. Under its own name from the start, a file that came there while
/// the sources were being read was added to, and a cancel deleted it.
fn working_name(dest: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = dest.parent().unwrap_or(Path::new(""));
    loop {
        let at = dir.join(format!(".rustyfiles-{}-{}.rar", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        if std::fs::symlink_metadata(&at).is_err() {
            return at;
        }
    }
}

fn run_rar(
    exe: &Path,
    sources: &[PathBuf],
    dest: &Path,
    level: u32,
    password: Option<&str>,
    progress: &mut dyn FnMut(Progress),
    cancelled: &dyn Fn() -> bool,
) -> Result<CompressStats> {
    if sources.is_empty() {
        bail!(crate::tr::tr("Eklenecek öğe yok"));
    }
    if dest.exists() {
        bail!("Dosya zaten var");
    }
    // Used for the statistics and the progress total; also validates the sources.
    let items = collect(sources, &[dest.to_path_buf()])?;
    // `Rar.exe` reads the paths itself, and might pack the item beside the one that was picked (see `exact`): better none than that.
    let paths = sources.iter().map(PathBuf::as_path).chain([dest]).filter(|p| has_misread(p)).map(|p| p.display().to_string());
    if let Some(name) = paths.chain(items.iter().filter(|i| i.name.split('/').any(misread)).map(|i| i.name.clone())).next() {
        bail!(crate::tr::tr("WinRAR “{name}” yerine başka bir öğeyi alabilir: içindeki bir ad nokta ya da boşlukla bitiyor ya da bir aygıtın adı. Adını değiştirin ya da ZIP veya 7z arşivi yapın.").replace("{name}", &name));
    }
    let total: u64 = items.iter().map(|i| i.size).sum();
    let mut ctx = CompressCtx {
        progress,
        cancelled,
        done: 0,
        total,
        last_emit: 0,
        was_cancelled: false,
        current: dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    };
    ctx.emit(true);

    let part = working_name(dest);
    let mut cmd = Command::new(exe);
    cmd.args(rar_args(sources, &part, level, password)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .context(crate::tr::tr("Rar.exe başlatılamadı"))?;
    // (read on a thread of its own: a full pipe would hold the child, and a read here would hold a cancel)
    let (tx, percents) = mpsc::channel();
    if let Some(out) = child.stdout.take() {
        std::thread::spawn(move || read_percents(out, tx));
    }
    let mut percent = None;
    let status = loop {
        if cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&part);
            return Err(Cancelled.into());
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                // The card stood at nothing until the end because only the start and the end
                // were reported (issue 4437).
                percent = percents.try_iter().last().or(percent);
                let archive_len = std::fs::metadata(&part).map_or(0, |m| m.len());
                ctx.done = progress_done(percent, archive_len, total, ctx.done);
                ctx.emit(false);
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = std::fs::remove_file(&part);
                return Err(anyhow::Error::new(e).context("Rar.exe izlenemedi"));
            }
        }
    };
    let code = status.code().unwrap_or(-1);
    // 0 = success, 1 = warning (e.g. a locked file was skipped; the archive is still valid)
    if code != 0 && code != 1 {
        let _ = std::fs::remove_file(&part);
        bail!("{} (kod {code})", exit_message(code));
    }
    // (the name may have been taken while the archive was being written: it gets a free one then, as the other kinds do)
    let path = crate::rename_free(&part, dest, true).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        anyhow::Error::new(e).context(crate::tr::tr("Arşiv kaydedilemedi: {path}").replace("{path}", &dest.display().to_string()))
    })?;
    ctx.done = total;
    ctx.emit(true);
    Ok(CompressStats {
        archive_bytes: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
        path,
        files: items.iter().filter(|i| !i.is_dir).count() as u64,
        dirs: items.iter().filter(|i| i.is_dir).count() as u64,
        bytes: total,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_are_separate_items() {
        let a = rar_args(&[PathBuf::from(r"C:\a b\x.txt"), PathBuf::from(r"C:\d")], Path::new(r"C:\o\o.rar"), 5, Some("p w"));
        let s: Vec<String> = a.iter().map(|x| x.to_string_lossy().into_owned()).collect();
        assert_eq!(
            s,
            ["a", "-ep1", "-r", "-idcdn", "-y", "-m3", "-hpp w", "--", r"C:\o\o.rar", r"C:\a b\x.txt", r"C:\d"]
        );
        let s: Vec<String> =
            rar_args(&[PathBuf::from("x")], Path::new("o.rar"), 0, None).iter().map(|x| x.to_string_lossy().into_owned()).collect();
        assert!(s.contains(&"-m0".to_string()) && !s.iter().any(|x| x.starts_with("-hp")));
        assert_eq!(method(9), 5);
        assert_eq!(method(99), 5);
        assert_eq!(method(1), 1);
        assert_eq!(method(0), 0);
    }

    #[test]
    fn progress_follows_the_percentage_without_claiming_the_end() {
        assert_eq!(progress_done(Some(40), 7, 1000, 0), 400, "not the archive's size (issue 5106)");
        assert_eq!(progress_done(Some(100), 7, 1000, 400), 999, "the child has not finished yet");
        assert_eq!(progress_done(Some(30), 7, 1000, 400), 400, "the reading never steps back");
        assert_eq!(progress_done(Some(50), 0, u64::MAX, 0), u64::MAX / 2);
        assert_eq!(progress_done(None, 400, 1000, 0), 400, "without a percentage, the archive's size");
        assert_eq!(progress_done(None, 1500, 1000, 400), 999, "headers can push the archive past the total");
        assert_eq!(progress_done(Some(50), 10, 0, 0), 0);
    }

    #[test]
    fn percentages_are_read_from_the_output_and_not_from_names() {
        let (tx, rx) = mpsc::channel();
        let out = b"\r\nCreating archive C:\\o\\a 50%.rar\r\n\x08\x08\x08\x08  0%\x08\x08\x08\x08 42%\x08\x08\x08\x08100%\r\n";
        read_percents(&out[..], tx);
        assert_eq!(rx.iter().collect::<Vec<_>>(), [0, 42, 100]);
    }

    #[test]
    fn rar_exe_is_graceful() {
        // None on machines without WinRAR; must never panic. When found, it must exist.
        if let Some(p) = rar_exe() {
            assert!(p.is_file());
        }
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-rar-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn existing_dest_is_refused() {
        let d = scratch("exists");
        let dest = d.join("x.rar");
        std::fs::write(&dest, b"x").unwrap();
        let src = d.join("s.txt");
        std::fs::write(&src, b"s").unwrap();
        let e = run_rar(Path::new("nonexistent-rar.exe"), &[src], &dest, 3, None, &mut |_| {}, &|| false).unwrap_err();
        assert!(format!("{e:#}").contains("Dosya zaten var"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"x");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Another program's file that comes to the archive's name meanwhile stays what it was, whether the packing ends or is cancelled.
    #[cfg(windows)]
    #[test]
    fn a_file_that_came_to_the_archives_name_is_left_alone() {
        let d = scratch("meanwhile");
        let (src, dest, exe) = (d.join("s.txt"), d.join("x.rar"), d.join("fake-rar.cmd"));
        std::fs::write(&src, b"s").unwrap();
        // (the eighth argument is the archive: see `args_are_separate_items`)
        std::fs::write(&exe, format!("@echo off\r\necho theirs>\"{}\"\r\necho packed>%8\r\n", dest.display())).unwrap();
        let done = run_rar(&exe, &[src.clone()], &dest, 3, None, &mut |_| {}, &|| false).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs\r\n");
        assert_eq!(std::fs::read(&done.path).unwrap(), b"packed\r\n");
        assert_eq!(done.path, d.join("x (2).rar"));

        std::fs::remove_file(&dest).unwrap();
        let e = run_rar(&exe, &[src], &dest, 3, None, &mut |_| {}, &|| dest.exists()).unwrap_err();
        assert!(e.is::<Cancelled>());
        assert_eq!(std::fs::read(&dest).unwrap(), b"theirs\r\n");
        let left = std::fs::read_dir(&d).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with(".rustyfiles-")).count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `Rar.exe` would be given the path of "Studio Inc." and read "Studio Inc": it says so instead, wherever the name is.
    #[cfg(windows)]
    #[test]
    fn a_name_windows_misreads_is_not_handed_to_rar() {
        let d = scratch("dot");
        for name in ["Studio Inc", "Studio Inc."] {
            std::fs::create_dir_all(format!(r"\\?\{}", d.join("job").join(name).display())).unwrap();
        }
        for src in [d.join("job"), d.join("job").join("Studio Inc.")] {
            let e = run_rar(Path::new("nonexistent-rar.exe"), &[src], &d.join("x.rar"), 3, None, &mut |_| {}, &|| false).unwrap_err();
            assert!(format!("{e:#}").contains("Studio Inc.”"), "{e:#}");
        }
        let _ = std::fs::remove_dir_all(format!(r"\\?\{}", d.display()));
    }

    #[test]
    fn missing_exe_gives_error_and_no_output() {
        let d = scratch("noexe");
        let src = d.join("s.txt");
        std::fs::write(&src, b"s").unwrap();
        let dest = d.join("y.rar");
        assert!(run_rar(Path::new("nonexistent-rar.exe"), &[src], &dest, 3, None, &mut |_| {}, &|| false).is_err());
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Needs a real WinRAR. Files that shrink to almost nothing: the progress still goes with the work (issue 5106).
    #[test]
    #[ignore]
    fn real_rar_progress_goes_with_the_work() {
        let Some(_) = rar_exe() else { return };
        let d = scratch("percent 50%");
        std::fs::create_dir_all(d.join("p")).unwrap();
        for i in 0..5000 {
            std::fs::write(d.join("p").join(format!("{i}.txt")), format!("line {i} of a text\r\n").repeat(400)).unwrap();
        }
        let dest = d.join("o 50%.rar");
        let mut seen = Vec::new();
        let st = compress_rar(&[d.join("p")], &dest, 5, None, &mut |p| seen.push(p.done_bytes * 100 / p.total_bytes), &|| false).unwrap();
        println!("archive is {}% of the files, progress {seen:?}", st.archive_bytes * 100 / st.bytes);
        assert!(st.archive_bytes < st.bytes / 10);
        assert!(seen.is_sorted());
        assert!(seen.iter().any(|p| (30..70).contains(p)), "{seen:?}");
        assert!(seen[seen.len() - 2] >= 80, "{seen:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Needs a real WinRAR.
    #[test]
    #[ignore]
    fn real_rar_roundtrip() {
        let Some(_) = rar_exe() else { return };
        let d = scratch("real");
        std::fs::create_dir_all(d.join("p")).unwrap();
        std::fs::write(d.join("p/a.txt"), b"merhaba").unwrap();
        let dest = d.join("o.rar");
        let st = compress_rar(&[d.join("p")], &dest, 5, Some("pw"), &mut |_| {}, &|| false).unwrap();
        assert_eq!(st.files, 1);
        let l = crate::list_with(&dest, &crate::Options { password: Some("pw".to_owned().into()), ..Default::default() }).unwrap();
        assert!(l.iter().any(|e| e.path.ends_with("a.txt")));
        let _ = std::fs::remove_dir_all(&d);
    }
}
