//! Recycle Bin through the shell namespace (list / restore / empty / info).
//! Blocking + COM: call off the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, PROPERTYKEY, S_OK, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::System::Variant::{PSTF_UTC, VARIANT, VariantToFileTime, VariantToStringAlloc, VariantToUInt64};
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFO, FOLDERID_RecycleBinFolder, IContextMenu, IEnumIDList, IShellFolder, IShellFolder2,
    KF_FLAG_DEFAULT, SHBindToObject, SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS,
    SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHGDN_FORPARSING, SHGDN_NORMAL,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_SHOWELEVATIONPROMPT, SHCreateShellItemArray, SHGetKnownFolderIDList, SHQUERYRBINFO, SHQueryRecycleBinW, StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, Interface, PCSTR, PCWSTR, s, w};

use crate::shell::ensure_com;

/// One item in the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleItem {
    /// Original file name as shown by Explorer.
    pub name: String,
    /// Folder the item was deleted from.
    pub original_location: String,
    /// Deletion time, Unix milliseconds (UTC); 0 when unknown.
    pub deleted_ms: i64,
    pub size: u64,
    /// Real location inside `$Recycle.Bin\<SID>\$R...`; also the key used by [`restore`].
    pub parsing_path: String,
    pub is_dir: bool,
}

// {9B174B33-40FF-11D2-A27E-00C04FC30871}: pid 2 = original location, pid 3 = date deleted.
const FMTID_DISPLACED: GUID = GUID::from_u128(0x9B174B33_40FF_11D2_A27E_00C04FC30871);
const PKEY_DELETED_FROM: PROPERTYKEY = PROPERTYKEY { fmtid: FMTID_DISPLACED, pid: 2 };
const PKEY_DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: FMTID_DISPLACED, pid: 3 };
// System.Size
const PKEY_SIZE: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC), pid: 12 };

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

fn bin_folder() -> anyhow::Result<IShellFolder2> {
    ensure_com();
    unsafe {
        let pidl = Pidl(SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)?);
        Ok(SHBindToObject::<_, _, IShellFolder2>(None, pidl.0, None)?)
    }
}

/// Calls `f(folder, relative_pidl)` for each item in the bin.
fn for_each_item(folder: &IShellFolder2, mut f: impl FnMut(&IShellFolder2, *mut ITEMIDLIST)) -> anyhow::Result<()> {
    unsafe {
        let mut en: Option<IEnumIDList> = None;
        let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
        let hr = folder.EnumObjects(HWND::default(), flags, &mut en);
        if hr != S_OK {
            hr.ok()?; // S_FALSE with no enumerator = empty bin
            return Ok(());
        }
        let Some(en) = en else { return Ok(()) };
        loop {
            let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if en.Next(&mut item, Some(&mut fetched)) != S_OK || fetched == 0 {
                break;
            }
            let p = Pidl(item[0]);
            f(folder, p.0);
        }
    }
    Ok(())
}

fn display_name(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, flags: windows::Win32::UI::Shell::SHGDNF) -> String {
    unsafe {
        let mut sr = STRRET::default();
        if folder.GetDisplayNameOf(pidl as *const _, flags, &mut sr).is_err() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        if StrRetToBufW(&mut sr, Some(pidl as *const _), &mut buf).is_ok() {
            crate::wide::from_wide(&buf)
        } else {
            String::new()
        }
    }
}

fn detail(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    unsafe { folder.GetDetailsEx(pidl as *const _, key).ok() }
}

fn read_item(folder: &IShellFolder2, pidl: *mut ITEMIDLIST) -> RecycleItem {
    // The bin reports the full original path as the "normal" name; keep only the file name.
    let full = display_name(folder, pidl, SHGDN_NORMAL);
    let name = full.rsplit('\\').next().unwrap_or(&full).to_string();
    let parsing_path = display_name(folder, pidl, SHGDN_FORPARSING);
    let original_location = detail(folder, pidl, &PKEY_DELETED_FROM)
        .and_then(|v| unsafe { VariantToStringAlloc(&v).ok() })
        .map(|p| unsafe {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .unwrap_or_default();
    let deleted_ms = detail(folder, pidl, &PKEY_DATE_DELETED)
        .and_then(|v| unsafe { VariantToFileTime(&v, PSTF_UTC).ok() })
        .map(|ft| rf_core::format::filetime_to_unix_ms(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64))
        .unwrap_or(0);
    let size = detail(folder, pidl, &PKEY_SIZE).and_then(|v| unsafe { VariantToUInt64(&v).ok() }).unwrap_or(0);
    // A compressed (zip) folder is a folder to the shell but also a stream (a file); only a folder the file system agrees is one is
    // drawn as one. The file system is asked only for what the shell calls a folder (the rest cost no extra call).
    let mut attrs: u32 = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
    let shell_ok = unsafe { folder.GetAttributesOf(&[pidl as *const _], &mut attrs) }.is_ok();
    let shell_folder = shell_ok && attrs & SFGAO_FOLDER.0 != 0;
    let shell_stream = shell_ok && attrs & SFGAO_STREAM.0 != 0;
    // (a junction or a directory link is not a directory to a look that does not follow links: for those the shell decides)
    let fs_is_dir = if shell_folder {
        std::fs::symlink_metadata(&parsing_path).ok().and_then(|m| rf_core::recycle_bin::fs_dir_answer(m.is_dir(), m.file_type().is_symlink()))
    } else {
        None
    };
    let is_dir = shell_folder && rf_core::recycle_bin::is_real_folder(shell_folder, shell_stream, fs_is_dir);
    RecycleItem { name, original_location, deleted_ms, size, parsing_path, is_dir }
}

/// Counts of what the shell says about the bin's items against what the file system says (a read-only probe, counts only):
/// `(items, shell says folder, shell says folder and stream, file system says directory, shell says folder but the file system a file)`.
pub fn attribute_survey() -> anyhow::Result<(usize, usize, usize, usize, usize)> {
    let folder = bin_folder()?;
    let mut s = (0usize, 0usize, 0usize, 0usize, 0usize);
    for_each_item(&folder, |f, p| {
        s.0 += 1;
        let mut attrs: u32 = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
        let ok = unsafe { f.GetAttributesOf(&[p as *const _], &mut attrs) }.is_ok();
        let (shell_folder, stream) = (ok && attrs & SFGAO_FOLDER.0 != 0, ok && attrs & SFGAO_STREAM.0 != 0);
        let fs_dir = std::fs::symlink_metadata(display_name(f, p, SHGDN_FORPARSING)).ok().map(|m| m.is_dir());
        s.1 += usize::from(shell_folder);
        s.2 += usize::from(shell_folder && stream);
        s.3 += usize::from(fs_dir == Some(true));
        s.4 += usize::from(shell_folder && fs_dir == Some(false));
    })?;
    Ok(s)
}

/// The keys as the shell lists them, for comparison with the direct listing.
pub fn list_keys_only() -> anyhow::Result<Vec<String>> {
    let folder = bin_folder()?;
    let mut out = Vec::new();
    for_each_item(&folder, |f, p| out.push(rf_core::recycle_bin::key_of(&display_name(f, p, SHGDN_FORPARSING))))?;
    Ok(out)
}

/// The bin's own verbs (restore, delete) are carried out by the shell's file engine; with no shell window they are refused with a true
/// message (`engine_guard::NoShellEngine`) instead of being started. There is no time limit on the verb itself once it runs: it has no
/// sign of life to wait for, and its conflict prompts wait for the user.
fn refuse_without_shell(op: crate::engine_guard::Op) -> anyhow::Result<()> {
    use crate::engine_guard::{NoShellEngine, Plan, plan, shell_present};
    match plan(op, shell_present()) {
        Plan::Shell => Ok(()),
        _ => Err(NoShellEngine { op }.into()),
    }
}

/// Lists everything in the Recycle Bin (all drives), in shell order.
pub fn list() -> anyhow::Result<Vec<RecycleItem>> {
    let folder = bin_folder()?;
    let mut out = Vec::new();
    for_each_item(&folder, |f, p| out.push(read_item(f, p)))?;
    Ok(out)
}

/// Restores `items` to their original locations by invoking the shell's "undelete" verb
/// (name-collision prompts come from the shell). Do not silently restore only part of a selection.
pub fn restore(items: &[RecycleItem]) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    // the bin's verb runs the shell's file engine: with no shell window it would sit in its own progress window for ever
    refuse_without_shell(crate::engine_guard::Op::RestoreFromBin)?;
    invoke_on(items, s!("undelete"))
}

/// What [`restore_moved`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restored {
    /// Put back where they were deleted from.
    pub done: Vec<(std::path::PathBuf, std::path::PathBuf)>,
    /// No longer in the bin (emptied, restored, or deleted for good meanwhile).
    pub gone: usize,
    /// Their old place is taken: left in the bin for the shell's restore, which asks what to do (original, item in the bin).
    pub taken: Vec<(std::path::PathBuf, std::path::PathBuf)>,
}

/// Puts items the app itself deleted back where they were, by moving each one's `$R` entry back to its old path and removing the
/// `$I` record beside it: what the bin's "undelete" does, without the shell's engine. `pairs` are (original path, path in the bin), as
/// the delete recorded them. Checked between items, `cancel` stops it.
///
/// Issue 571: the undo of a delete ran the shell's verb, which never came back when the items were no longer in the bin (it waited on
/// something nobody saw), and Cancel could not reach into it; the Status Center showed the restore running for ever.
pub fn restore_moved(pairs: &[(std::path::PathBuf, std::path::PathBuf)], cancel: &dyn Fn() -> bool) -> Restored {
    let mut out = Restored::default();
    for (orig, bin) in pairs {
        if cancel() {
            break;
        }
        let (to, from) = (crate::wide::exact(orig), crate::wide::exact(bin));
        if std::fs::symlink_metadata(&from).is_err() {
            out.gone += 1;
            continue;
        }
        if std::fs::symlink_metadata(&to).is_ok() {
            out.taken.push((orig.clone(), bin.clone()));
            continue;
        }
        if let Some(dir) = to.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // (never over a file that took the old name since the check above: it goes to `taken` like one that was there before)
        match crate::fileops::rename_no_replace(bin, orig) {
            Ok(()) => {
                out.done.push((orig.clone(), bin.clone()));
                if let Some(info) = info_record_of(bin) {
                    let _ = std::fs::remove_file(crate::wide::exact(&info));
                }
            }
            // (another volume, a lock: the shell's restore may still manage it)
            Err(e) => {
                log::warn!("restore {}: {e}", orig.display());
                out.taken.push((orig.clone(), bin.clone()));
            }
        }
    }
    if !out.done.is_empty() {
        // (the bin may be empty now: its icon and views are told, as after a fast recycle)
        crate::fastrecycle::notify_bin();
    }
    out
}

/// The `$I` record of a bin entry `$R…` (same folder, same rest of the name).
fn info_record_of(bin: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = bin.file_name()?.to_string_lossy().into_owned();
    let rest = name.strip_prefix("$R")?;
    Some(bin.with_file_name(format!("$I{rest}")))
}

/// Cuts `items` to the clipboard with the bin's own "cut" verb, as Explorer's Ctrl+X in the bin does: a paste then restores them into
/// the folder pasted into, under their own names, and the bin forgets them (a Discord request, 2026-11-29: "use Ctrl + X on a file or
/// folder directly in the Recycle Bin, rather than having to restore it, locate it in its original folder, and then move it"). The
/// paste must be the shell's too (`ctxmenu::invoke_verb` "paste" on the folder): the clipboard holds the bin's `$R` names.
pub fn cut(items: &[RecycleItem]) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    invoke_on(items, s!("cut"))
}

/// The bin's own data object for its items whose keys (`rf_core::recycle_bin::key_of` of the parsing path) are `keys`: what File
/// Explorer drags out of the bin. Dropped on a folder it restores the items there under their own names; its file list (`CF_HDROP`)
/// holds their `$R` names, which is all a window that only reads paths sees (ours: [`drop_into`]).
fn data_object(keys: &[String]) -> anyhow::Result<windows::Win32::System::Com::IDataObject> {
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty() && found.len() == keys.len(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    let raw: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
    Ok(unsafe { folder.GetUIObjectOf(HWND::default(), &raw, None)? })
}

/// Drags items of the bin out of the app, as File Explorer drags them out of its bin (issue 1817: "Cannot drag files from Recycle
/// Bin to another folder"): let go over a folder, they are restored there under their own names. A move only, as Explorer's bin
/// allows. Runs the modal drag on the calling thread, the drag thread (`sta::run_drag`), like `dnd::drag_out`.
pub fn drag_out(owner: HWND, ui_thread: u32, keys: &[String]) -> anyhow::Result<windows::Win32::System::Ole::DROPEFFECT> {
    let data = data_object(keys)?;
    crate::dnd::drag_data(owner, ui_thread, data, windows::Win32::System::Ole::DROPEFFECT_MOVE)
}

/// Items of the bin dropped on one of our windows, given as the `$R` paths of the drop's file list: the bin's own data object for
/// them is dropped on `dir` with the shell, which restores them there under their own names. Moving the `$R` paths with our own
/// engine would leave them named `$R…` and leave their `$I` records in the bin. Call on the shell STA thread (`sta::run`).
pub fn drop_into(owner: HWND, dir: &std::path::Path, bin_paths: &[std::path::PathBuf]) -> anyhow::Result<()> {
    // (the shell's file engine does the move: with no shell window it would sit in its own progress window for ever)
    refuse_without_shell(crate::engine_guard::Op::RestoreFromBin)?;
    let keys: Vec<String> = bin_paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let data = data_object(&keys)?;
    crate::sendto::drop_data(owner, dir, &data, windows::Win32::System::Ole::DROPEFFECT_MOVE)
}

/// Whether `path` lies inside a Recycle Bin (`X:\$Recycle.Bin\...`): what the bin's "cut" puts on the clipboard.
pub fn in_bin(path: &std::path::Path) -> bool {
    path.to_string_lossy().to_lowercase().contains("\\$recycle.bin\\")
}

/// Invokes the bin's verb `verb` on the items of the bin that are `items`.
fn invoke_on(items: &[RecycleItem], verb: PCSTR) -> anyhow::Result<()> {
    let folder = bin_folder()?;
    let wanted: Vec<String> = items.iter().map(|i| i.parsing_path.clone()).collect();
    // (the ID lists are kept alive past the lookup: the verb is invoked on them)
    let found = find_by_keys(&folder, &wanted)?;
    anyhow::ensure!(!found.is_empty() && found.len() == wanted.len(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    unsafe {
        let raw: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
        let cm: IContextMenu = folder.GetUIObjectOf(HWND::default(), &raw, None)?;
        let menu = CreatePopupMenu()?;
        let res = (|| -> anyhow::Result<()> {
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL).ok()?;
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: verb,
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            cm.InvokeCommand(&info)?;
            Ok(())
        })();
        let _ = DestroyMenu(menu);
        res
    }
}

/// Keep the spelling for ParseDisplayName (issue 2113). Unicode lowercasing can change a path's length.
fn find_by_keys(folder: &IShellFolder2, wanted: &[String]) -> anyhow::Result<Vec<Pidl>> {
    let bin: IShellFolder = folder.cast()?;
    let mut asked = HashSet::new();
    let mut found = Vec::new();
    for path in wanted {
        let key = rf_core::recycle_bin::key_of(path);
        if path.is_empty() || !asked.insert(key.clone()) {
            continue;
        }
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut child = std::ptr::null_mut();
        let result = unsafe { bin.ParseDisplayName(HWND::default(), None, PCWSTR(w.as_ptr()), None, &mut child, std::ptr::null_mut()) };
        if let Err(e) = result {
            // Only a missing item may be skipped. A partial selection on a shell error would silently omit files.
            if std::fs::symlink_metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            return Err(e.into());
        }
        let pidl = Pidl(child);
        anyhow::ensure!(!child.is_null() && rf_core::recycle_bin::key_of(&display_name(folder, child, SHGDN_FORPARSING)) == key,
            crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
        found.push(pidl);
    }
    Ok(found)
}

/// The items of the bin whose keys are `keys`, as the shell's listing shows them, found from the keys themselves. A key the bin
/// does not have any more is left out. What the undo of a delete asks for instead of listing the whole bin and keeping the items
/// whose path matched (issue 2113: that listing asks the file system for every item one after the other, minutes for a big bin).
pub fn items_by_keys(keys: &[String]) -> anyhow::Result<Vec<RecycleItem>> {
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    Ok(found.iter().map(|p| read_item(&folder, p.0)).collect())
}

/// Flags for the first (quiet) pass of deleting items from the Recycle Bin: suppresses duplicate confirmations and
/// keeps the empty, frozen shell progress window away (issue #870).
const BIN_DELETE_QUIET_FLAGS: u32 = FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0;

/// Flags for the elevation retry pass when the quiet pass hit an access-denied / elevation-required error on a
/// protected item (such as a folder originally from `C:\ProgramData`, issue #4819): keeps `FOF_NOCONFIRMATION`
/// because rustyfiles already confirmed, enables `FOFX_SHOWELEVATIONPROMPT`, and omits `FOF_NOERRORUI`/`FOF_SILENT`
/// so Windows can present its administrator / UAC elevation prompt.
const BIN_DELETE_ELEVATE_FLAGS: u32 = FOF_NOCONFIRMATION.0 | FOFX_SHOWELEVATIONPROMPT.0;

/// Deletes exactly the items whose keys are given, for good: the shell's file engine deletes the bin's own items (built from the
/// bin's ID list and theirs), so the item's `$R` data and `$I` record go together, and its scope is only the items found by key.
/// No keys, or none found: an error, nothing is deleted.
pub fn delete_by_keys(keys: &[String]) -> anyhow::Result<()> {
    anyhow::ensure!(!keys.is_empty(), "no items to delete");
    refuse_without_shell(crate::engine_guard::Op::DeleteFromBin)?;
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    anyhow::ensure!(found.len() <= keys.len(), "more items matched than were asked for");
    // Through the shell's file engine, told not to ask: our own dialog has asked already. The bin's "delete" verb asked again in a
    // window of its own whatever the flags said (seen 2026-12-03: SEE_MASK_FLAG_NO_UI did not keep it away), with no owner, so it
    // could open behind rustyfiles and look like an empty, frozen dialog (issue 870). The engine's own progress window is left out
    // too (FOF_SILENT): it still came up empty and frozen, as it opened on the shell thread, which does not paint while the engine
    // works, and it took the foreground from rustyfiles (issue 870 again in 1.1.6; measured with the test below).
    // If that quiet pass hits an access-denied / elevation-required failure (e.g. a folder from ProgramData, issue #4819),
    // retry only the remaining items with `BIN_DELETE_ELEVATE_FLAGS` so Windows can ask for administrator rights.
    let root = Pidl(unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)? });
    let mut initial = Some(found);
    run_delete_passes(
        |flags| {
            let pidls = match initial.take() {
                Some(first) => first,
                None => {
                    let remaining = find_by_keys(&folder, keys)?;
                    if remaining.is_empty() {
                        return Ok(None);
                    }
                    remaining
                }
            };
            let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
            let items = unsafe { SHCreateShellItemArray(Some(root.0), None, Some(&children))? };
            crate::fileops::delete_array_pass(&items, flags).map(Some)
        },
        crate::fastrecycle::notify_bin,
    )
}

/// Runs the quiet Recycle Bin delete pass first, retrying remaining items with [`BIN_DELETE_ELEVATE_FLAGS`] only when
/// the quiet pass recorded an access-denied or elevation-required error (issue #4819).
fn run_delete_passes(
    mut run_pass: impl FnMut(u32) -> anyhow::Result<Option<crate::fileops::DeleteArrayPass>>,
    notify: impl FnOnce(),
) -> anyhow::Result<()> {
    let Some(first) = run_pass(BIN_DELETE_QUIET_FLAGS)? else {
        return finish_delete_items(false, notify);
    };
    let needs_elevation = first.failures.iter().any(|&hr| crate::fileops::needs_rights(hr));
    if !needs_elevation {
        if let Some(err) = first.perform_err {
            notify();
            return Err(delete_error(err));
        }
        return finish_delete_items(first.aborted, notify);
    }
    match run_pass(BIN_DELETE_ELEVATE_FLAGS)? {
        Some(second) => {
            if let Some(err) = second.perform_err {
                notify();
                return Err(delete_error(err));
            }
            finish_delete_items(second.aborted, notify)
        }
        None => finish_delete_items(false, notify),
    }
}

fn delete_error(err: windows::core::Error) -> anyhow::Error {
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::UI::Shell::COPYENGINE_E_USER_CANCELLED;
    if err.code() == COPYENGINE_E_USER_CANCELLED || err.code() == ERROR_CANCELLED.to_hresult() {
        rf_core::recycle_bin::DeleteCancelled.into()
    } else {
        err.into()
    }
}

fn finish_delete_items(aborted: bool, notify: impl FnOnce()) -> anyhow::Result<()> {
    // Deleting bin items through IFileOperation does not update the shell's Recycle Bin icon state on its own (issue 1844).
    notify();
    anyhow::ensure!(!aborted, rf_core::recycle_bin::DeleteCancelled);
    Ok(())
}

/// Keep the same directories for both checks (issue 2113). A disconnected drive must make verification
/// fail, not turn every item on it into a successful deletion. Only the selected drives can be affected.
pub struct ShellBin {
    dirs: Vec<PathBuf>,
    paths: HashMap<String, String>,
}

impl ShellBin {
    pub fn new(paths: &[String]) -> Self {
        let dirs: HashSet<_> = paths.iter().filter_map(|p| Path::new(p).parent().map(Path::to_owned)).collect();
        let paths = paths.iter().map(|p| (rf_core::recycle_bin::key_of(p), p.clone())).collect();
        Self { dirs: dirs.into_iter().collect(), paths }
    }
}

const SHELL_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

impl rf_core::recycle_bin::BinBackend for ShellBin {
    fn list_keys(&self) -> anyhow::Result<Vec<String>> {
        keys_of_dirs(&self.dirs)
    }
    fn delete_keys(&self, keys: &[String]) -> anyhow::Result<()> {
        let paths = keys.iter().map(|k| self.paths.get(k).cloned()).collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow::anyhow!(crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı")))?;
        crate::sta::call(SHELL_LIMIT, move || delete_by_keys(&paths)).unwrap_or_else(|| Err(anyhow::Error::new(rf_core::recycle_bin::TimedOut)))
    }
}

/// One piece of work on the whole bin at a time, in every process of the session.
///
/// WHY (issue 5976): the busy flag lived on one Recycle Bin page, so Empty Recycle Bin from another place ran while a delete of the
/// picked items was still going. Both worked on the same tens of thousands of items and the delete then ran on paths the emptying had
/// already removed. The Dock and the desktop have menus of their own and can be another process than the file window, so this is a named
/// mutex. Callers keep this work off the interface thread (see the module note). After ten minutes the work goes on without the lock:
/// another process that hangs must not lock the bin for good.
struct BinWork(HANDLE);

impl BinWork {
    fn wait() -> Option<BinWork> {
        let work = Self::try_for(600_000);
        if work.is_none() {
            log::warn!("recycle bin: other work on it did not end in ten minutes; going on beside it");
        }
        work
    }

    fn try_for(ms: u32) -> Option<BinWork> {
        let handle = unsafe { CreateMutexW(None, false, w!("Local\\rustyfiles-recycle-bin")) }.ok()?;
        let got = unsafe { WaitForSingleObject(handle, ms) };
        // (abandoned: whoever held it ended in the middle, and its work with it)
        if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
            return Some(BinWork(handle));
        }
        let _ = unsafe { CloseHandle(handle) };
        None
    }
}

impl Drop for BinWork {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// Deletes the picked items for good and checks the result against the bin listing before and after, holding the
/// bin work lock for the whole of it so an emptying cannot slip in between the listing and the delete (issue 5976).
pub fn delete_verified(keys: &[String]) -> rf_core::recycle_bin::DeleteReport {
    let _work = BinWork::wait();
    rf_core::recycle_bin::delete_through(&ShellBin::new(keys), keys)
}

/// Empties the bin on all drives. With `confirm == false` no confirmation dialog, progress UI or
/// sound is shown (the caller is expected to have asked already). Waits while picked items are being
/// deleted, and a delete waits while this runs (issue 5976); not while Windows' own question is open, which can stand for hours.
pub fn empty(confirm: bool) -> anyhow::Result<()> {
    let work = BinWork::wait();
    if confirm {
        // The user can say No, or another item can arrive while Windows asks.
        drop(work);
        return empty_locked(true);
    }
    empty_locked(false)?;
    // The sidebar and desktop already asked. Windows can return success with items left (issue 5160).
    let left = checked_count()?;
    anyhow::ensure!(left == 0, crate::tr::tr("Geri Dönüşüm Kutusu'nda {count} öğe kaldı").replace("{count}", &left.to_string()));
    Ok(())
}

/// [`empty`] itself; the caller has waited for the other work on the bin.
fn empty_locked(confirm: bool) -> anyhow::Result<()> {
    ensure_com();
    let flags = if confirm { 0 } else { SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND };
    unsafe { SHEmptyRecycleBinW(crate::fileops::dialog_owner(), PCWSTR::null(), flags) }.map_err(delete_error)
}

/// Windows can count zero while a folder without its record still holds files (issue 3183).
/// Check only a reported zero. A disagreement means we can't verify the result, never permission
/// to delete anything directly from the bin's storage.
fn checked_count() -> anyhow::Result<u64> {
    let (n, _) = info()?;
    if n == 0 {
        let (dirs, complete) = user_dirs()?;
        check_empty_storage(&dirs, complete)?;
    }
    Ok(n)
}

fn check_empty_storage(dirs: &[PathBuf], complete: bool) -> anyhow::Result<()> {
    if !complete {
        log::warn!("recycle bin: some drives could not be checked after Windows reported an empty bin");
    }
    let left = keys_of_dirs(dirs)?.len();
    if left != 0 {
        log::warn!("recycle bin: Windows counts zero but {left} item(s) remain on disk");
        anyhow::bail!(crate::tr::tr("Geri Dönüşüm Kutusu boşaltılamadı"));
    }
    Ok(())
}

/// Empties the bin on all drives and verifies the remaining item count before and after (issue 5160).
pub fn empty_verified(confirm: bool) -> rf_core::recycle_bin::EmptyReport {
    let _work = BinWork::wait();
    struct SystemEmpty {
        confirm: bool,
    }
    impl rf_core::recycle_bin::EmptyBackend for SystemEmpty {
        fn count(&self) -> anyhow::Result<u64> {
            checked_count()
        }
        fn empty(&self) -> anyhow::Result<()> {
            empty_locked(self.confirm)
        }
    }
    rf_core::recycle_bin::empty_through(&SystemEmpty { confirm })
}

/// `(item_count, total_bytes)` across all drives.
pub fn info() -> anyhow::Result<(u64, u64)> {
    let mut i = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut i)? };
    Ok((i.i64NumItems.max(0) as u64, i.i64Size.max(0) as u64))
}

// ---------------------------------------------------------------------------------------------------------------------
// Reading the bin from its own files
// ---------------------------------------------------------------------------------------------------------------------
//
// WHY (issue 2113): the shell's view of the bin asks the file system for every item one after the other (125,000 items took the shell thread
// half an hour of one core, and the shared shell thread is the one the start menu's app list, the dock's icons and the context
// menus wait on). The bin keeps the same facts in a small `$I...` record beside every item (`crate::fastrecycle` writes them
// itself), and listing the folders took 168 ms. So what only asks "what is in the bin" reads those records and never touches
// the shell thread; restore, delete and drag are still the shell's own verbs, but they no longer look their items up in a listing
// of the whole bin either: a key is the item's path inside the bin's storage, and the bin folder finds an item from it at once.

/// The longest a record is taken to be. The longest path Windows can write is 32,767 characters (65,534 bytes with the header).
const RECORD_MAX: u64 = 128 * 1024;

/// What a bin record (`$I...`) says about the item beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoRecord {
    /// The item's size in bytes when it was recycled.
    pub size: u64,
    /// The deletion time as a FILETIME (UTC).
    pub deleted: u64,
    /// Where the item was deleted from, as a full path.
    pub original: String,
}

/// Reads a bin record, in either format Windows writes (`crate::fastrecycle::info_bytes` makes version 2). `None` when the
/// bytes are not a record of a version this knows, or say nothing about a path.
pub fn parse_info_record(bytes: &[u8]) -> Option<InfoRecord> {
    let word = |at: usize| -> Option<u64> { bytes.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())) };
    let version = word(0)?;
    let size = word(8)?;
    let deleted = word(16)?;
    let units: Vec<u16> = match version {
        // (the path's length in UTF-16 units comes first, the NUL at its end counted)
        2 => {
            let len = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..28usize.checked_add(len.checked_mul(2)?)?)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
        }
        // (Windows Vista and 7: no length, the path always takes 260 characters)
        1 => bytes.get(24..24 + 260 * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
        _ => return None,
    };
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let original = String::from_utf16_lossy(&units[..end]);
    (!original.is_empty()).then_some(InfoRecord { size, deleted, original })
}

fn read_record(input: impl std::io::Read) -> std::io::Result<Option<InfoRecord>> {
    use std::io::Read;
    let mut bytes = Vec::with_capacity(544);
    input.take(RECORD_MAX + 1).read_to_end(&mut bytes)?;
    Ok(if bytes.len() as u64 > RECORD_MAX { None } else { parse_info_record(&bytes) })
}

/// Where the reads of the bin that are under way stand, by drive, for the log: a page that said "Loading..." for good left nothing to
/// go by (issue 4962).
static READING: std::sync::Mutex<std::collections::BTreeMap<char, String>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn reading(letter: char, what: String) {
    READING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(letter, what);
}

fn read_done(letter: char) {
    READING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&letter);
}

/// What the reads of the bin are looking at now; empty when none is under way.
pub fn reading_now() -> String {
    READING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).values().cloned().collect::<Vec<_>>().join(", ")
}

/// The local drives, which may have a bin: removable, fixed and RAM disks (issue 622). Network drives may be offline.
fn bin_letters() -> anyhow::Result<Vec<char>> {
    let mask = unsafe { GetLogicalDrives() };
    anyhow::ensure!(mask != 0, std::io::Error::last_os_error());
    Ok((0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i as u8) as char)
        .filter(|c| {
            let root: Vec<u16> = format!("{c}:\\").encode_utf16().chain(std::iter::once(0)).collect();
            let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
            matches!(kind, 2 | 3 | 6) // removable, fixed or RAM disk
        })
        .collect())
}

/// This user's bin folder on one drive, when there is one. The second result is false when the drive could not be checked.
fn user_dir_on(l: char, sid: &str) -> (Option<PathBuf>, bool) {
    // a FAT or exFAT volume has no per-user bin folders: Windows puts the $I/$R files straight into X:\$Recycle.Bin (seen on an
    // exFAT disk here, 2026-12-21), and the bin looked empty in rustyfiles while Explorer's was full (issue 4722)
    reading(l, format!("the volume {l}:"));
    let fs = crate::drives::label_and_fs_of(Path::new(&format!("{l}:\\"))).map(|(_, fs)| fs).unwrap_or_default();
    let dir = bin_dir_for(l, sid, &fs);
    reading(l, dir.display().to_string());
    let found = match dir.try_exists() {
        Ok(true) => (Some(dir), true),
        Ok(false) => (None, true),
        // Empty card readers can have a drive letter but no mounted medium.
        Err(e) if e.raw_os_error() == Some(windows::Win32::Foundation::ERROR_NOT_READY.0 as i32) => (None, true),
        Err(e) => {
            log::debug!("recycle bin {}: {e}", dir.display());
            (None, false)
        }
    };
    read_done(l);
    found
}

/// The bin folders of all local drives, for the one-shot reads. The second result says whether all of them could be checked, so a
/// failed check cannot mean "empty".
fn user_dirs() -> anyhow::Result<(Vec<PathBuf>, bool)> {
    let sid = crate::dock::startuser::current_sid().ok_or_else(|| anyhow::anyhow!("missing user SID"))?;
    let (mut dirs, mut complete) = (Vec::new(), true);
    for l in bin_letters()? {
        let (dir, checked) = user_dir_on(l, &sid);
        dirs.extend(dir);
        complete &= checked;
    }
    Ok((dirs, complete))
}

/// The folder of a drive's Recycle Bin that holds this user's `$I`/`$R` files: `X:\$Recycle.Bin\<SID>` on NTFS and ReFS, the bin's own
/// root on FAT, FAT32 and exFAT, which have no per-user folders (issue 4722).
fn bin_dir_for(letter: char, sid: &str, file_system: &str) -> PathBuf {
    let root = PathBuf::from(format!("{letter}:\\$Recycle.Bin"));
    if file_system.to_ascii_uppercase().contains("FAT") { root } else { root.join(sid) }
}

fn directory_attribute(attributes: u32) -> bool {
    attributes & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0 != 0
}

/// The bin item the record `record` (an `$I...` file's name) in the bin folder `dir` stands for, as the shell's listing shows it.
/// `None` when the item's own `$R...` file is not there any more (the bin no longer has it, and the shell does not show it).
fn item_of_record(dir: &Path, record: &str, rec: &InfoRecord) -> std::io::Result<Option<RecycleItem>> {
    use std::os::windows::fs::MetadataExt;
    let Some(rest) = record.strip_prefix("$I") else { return Ok(None) };
    let parsing = dir.join(format!("$R{rest}"));
    let meta = match std::fs::symlink_metadata(&parsing) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // The directory attribute distinguishes file and directory links without following either target.
    let is_dir = directory_attribute(meta.file_attributes());
    let (original_location, name) = match rec.original.rsplit_once('\\') {
        // (the shell shows the root of a drive with its backslash: "D:\", not "D:")
        Some((folder, name)) => (if folder.ends_with(':') { format!("{folder}\\") } else { folder.to_string() }, name.to_string()),
        None => (String::new(), rec.original.clone()),
    };
    Ok(Some(RecycleItem {
        name,
        original_location,
        deleted_ms: rf_core::format::filetime_to_unix_ms(rec.deleted),
        size: rec.size,
        parsing_path: parsing.to_string_lossy().into_owned(),
        is_dir,
    }))
}

/// A broken pair is not a row. Keep read errors separate so an unavailable drive never counts as empty.
#[derive(Default)]
pub struct Listing {
    pub skipped: usize,
    pub errors: usize,
}

fn visit_records(dirs: &[PathBuf], cancel: &dyn Fn() -> bool, mut visit: impl FnMut(RecycleItem) -> bool) -> Listing {
    let mut result = Listing::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            result.errors += 1;
            continue;
        };
        for entry in entries {
            if cancel() {
                return result;
            }
            let Ok(e) = entry else {
                result.errors += 1;
                continue;
            };
            let record = e.file_name();
            let record = record.to_string_lossy();
            if !record.starts_with("$I") {
                continue;
            }
            match std::fs::File::open(e.path()).and_then(read_record).and_then(|rec| match rec {
                Some(rec) => item_of_record(dir, &record, &rec),
                None => Ok(None),
            }) {
                Ok(Some(item)) => if !visit(item) { return result; },
                Ok(None) => result.skipped += 1,
                Err(_) => result.errors += 1,
            }
        }
    }
    result
}

fn list_records(dirs: &[PathBuf], batch: usize, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<RecycleItem>)) -> Listing {
    let mut out = Vec::new();
    let result = visit_records(dirs, cancel, |item| {
        out.push(item);
        if out.len() >= batch.max(1) {
            on_batch(std::mem::take(&mut out));
        }
        true
    });
    if !out.is_empty() && !cancel() {
        on_batch(out);
    }
    result
}

/// What the read of one drive's bin came to.
#[derive(Default)]
struct DriveRead {
    listing: Listing,
    /// The drive has a bin folder of this user.
    found: bool,
    /// The drive could be checked.
    complete: bool,
}

/// How long one drive's bin may take before the log names it.
const SLOW_DRIVE: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads the drives side by side and hands on each drive's rows as they come: one after another, a drive that had to wake up first
/// kept back the rows of all the others (issue 5185: seconds of "Loading..." for a few small files). `cancel` ends the wait at once,
/// also when a drive does not answer; its thread stops by itself when it does.
fn read_drives(
    letters: &[char],
    read: std::sync::Arc<dyn Fn(char, &dyn Fn() -> bool, &mut dyn FnMut(Vec<RecycleItem>)) -> DriveRead + Send + Sync>,
    cancel: &dyn Fn() -> bool,
    on_batch: &mut dyn FnMut(Vec<RecycleItem>),
) -> DriveRead {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::RecvTimeoutError;
    enum Part {
        Rows(Vec<RecycleItem>),
        Done(DriveRead),
    }
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    // (bounded: the disk must not run far ahead of the page)
    let (tx, rx) = std::sync::mpsc::sync_channel::<Part>(3);
    let mut whole = DriveRead { complete: true, ..Default::default() };
    for &l in letters {
        let (tx, stop, read) = (tx.clone(), stop.clone(), read.clone());
        let started = std::thread::Builder::new().name("bin-read".into()).spawn(move || {
            let done = read(l, &|| stop.load(Ordering::Relaxed), &mut |rows| {
                if tx.send(Part::Rows(rows)).is_err() {
                    stop.store(true, Ordering::Relaxed);
                }
            });
            let _ = tx.send(Part::Done(done));
        });
        if started.is_err() {
            whole.complete = false;
        }
    }
    drop(tx);
    loop {
        if cancel() {
            stop.store(true, Ordering::Relaxed);
            return whole;
        }
        match rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(Part::Rows(rows)) => on_batch(rows),
            Ok(Part::Done(d)) => {
                whole.listing.skipped += d.listing.skipped;
                whole.listing.errors += d.listing.errors;
                whole.found |= d.found;
                whole.complete &= d.complete;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return whole,
        }
    }
}

pub fn load_records(batch: usize, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<RecycleItem>)) -> anyhow::Result<Listing> {
    let sid = crate::dock::startuser::current_sid().ok_or_else(|| anyhow::anyhow!("missing user SID"))?;
    let read = move |l: char, stop: &dyn Fn() -> bool, rows: &mut dyn FnMut(Vec<RecycleItem>)| {
        let started = std::time::Instant::now();
        let (dir, complete) = user_dir_on(l, &sid);
        let listing = match &dir {
            Some(d) => {
                reading(l, format!("the records of {}", d.display()));
                list_records(std::slice::from_ref(d), batch, stop, rows)
            }
            None => Listing::default(),
        };
        read_done(l);
        if started.elapsed() >= SLOW_DRIVE {
            log::warn!("recycle bin: the read of drive {l}: took {} ms", started.elapsed().as_millis());
        }
        DriveRead { listing, found: dir.is_some(), complete }
    };
    let whole = read_drives(&bin_letters()?, std::sync::Arc::new(read), cancel, on_batch);
    if !whole.found && !whole.complete && !cancel() {
        // If storage is unavailable, try the shell on the caller's background thread (issue 2113).
        let items = list()?;
        for chunk in items.chunks(batch.max(1)) {
            if cancel() { break; }
            on_batch(chunk.to_vec());
        }
        return Ok(Listing::default());
    }
    let mut result = whole.listing;
    result.errors += usize::from(!whole.complete);
    Ok(result)
}

fn has_records(dirs: &[PathBuf]) -> Option<bool> {
    let mut full = false;
    let result = visit_records(dirs, &|| false, |_| {
        full = true;
        false
    });
    (full || result.errors == 0).then_some(full)
}

/// A short read can include USB disks even though a permanent watch would prevent ejecting them (issue 622).
pub fn is_full() -> Option<bool> {
    let (dirs, complete) = user_dirs().ok()?;
    has_records(&dirs).filter(|full| *full || complete)
}

fn latest_in(dirs: &[PathBuf]) -> anyhow::Result<Option<RecycleItem>> {
    use std::io::{ErrorKind, Read};
    let folders = dirs.iter().map(std::fs::read_dir).collect::<std::io::Result<Vec<_>>>()?;
    let entries = std::sync::Mutex::new(folders.into_iter().flatten().enumerate());

    // Issue 2113: both record formats store the deletion FILETIME in bytes 16..24.
    // Only a possible winner needs its path decoded and its $R entry checked.
    let scan = || -> std::io::Result<Option<((u64, usize), RecycleItem)>> {
        let mut best = None;
        loop {
            let Some((index, entry)) = entries.lock().unwrap().next() else { break };
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("$I") {
                continue;
            }
            let path = entry.path();
            let mut file = std::fs::File::open(&path)?;
            let mut header = [0u8; 24];
            if let Err(e) = file.read_exact(&mut header) {
                if e.kind() == ErrorKind::UnexpectedEof {
                    continue;
                }
                return Err(e);
            }
            // The last entry wins a tie, independent of which reader finished first.
            let rank = (u64::from_le_bytes(header[16..24].try_into().unwrap()), index);
            if best.as_ref().is_some_and(|(old, _)| *old >= rank) {
                continue;
            }
            if let Some(record) = read_record(header.as_slice().chain(file))?
                && let Some(item) = item_of_record(path.parent().unwrap(), &name, &record)?
            {
                best = Some((rank, item));
            }
        }
        Ok(best)
    };

    // Reading headers with one helper took 10 s for 145k records, down from 26 s for full records (issue 2113).
    std::thread::scope(|scope| {
        let helper = std::thread::Builder::new().spawn_scoped(scope, &scan).ok();
        let local = scan()?;
        let other = match helper {
            Some(handle) => handle.join().map_err(|_| anyhow::anyhow!("recycle bin reader failed"))??,
            None => None,
        };
        Ok(local.into_iter().chain(other).max_by_key(|(rank, _)| *rank).map(|(_, item)| item))
    })
}

/// Both "restore last" menus need just one item (issue 2113). Never restore an older item on an incomplete scan.
pub fn latest_item() -> anyhow::Result<Option<RecycleItem>> {
    let (dirs, complete) = user_dirs()?;
    anyhow::ensure!(complete, "incomplete recycle bin listing");
    latest_in(&dirs)
}

fn keys_of_dirs(dirs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir)? {
            let e = entry?;
            if e.file_name().to_string_lossy().starts_with("$R") {
                out.push(rf_core::recycle_bin::key_of(&e.path().to_string_lossy()));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// Issue 4722: on FAT and exFAT the bin's files stand in the bin's root, on NTFS in the user's own folder.
    #[test]
    fn a_fat_volume_keeps_its_bin_files_in_the_bin_root() {
        use std::path::PathBuf;
        assert_eq!(super::bin_dir_for('F', "S-1-5-21-1", "exFAT"), PathBuf::from(r"F:\$Recycle.Bin"));
        assert_eq!(super::bin_dir_for('G', "S-1-5-21-1", "FAT32"), PathBuf::from(r"G:\$Recycle.Bin"));
        assert_eq!(super::bin_dir_for('C', "S-1-5-21-1", "NTFS"), PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1"));
        assert_eq!(super::bin_dir_for('D', "S-1-5-21-1", ""), PathBuf::from(r"D:\$Recycle.Bin\S-1-5-21-1"), "unknown: as before");
    }

    use super::*;

    /// Items of the bin dropped on a folder (issue 1817), as a drop on one of our windows hands them over (their `$R` paths): they
    /// arrive there under their own names and leave the bin. Changes the user's bin (one file of this test goes in and out), so it
    /// runs only when asked: `cargo test -p rf-win --lib dropped_from_the_bin -- --ignored`.
    #[test]
    #[ignore]
    fn dropped_from_the_bin_on_a_folder_it_is_restored_there() {
        let root = std::env::temp_dir().join(format!("rf-bindrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let name = format!("rf-bindrop-{}.txt", std::process::id());
        std::fs::write(from.join(&name), b"drop me").unwrap();
        crate::fileops::delete(&[from.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        let bin_path = std::path::PathBuf::from(&item.parsing_path);
        let dir = to.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let _ = tx.send(drop_into(owner, &dir, &[bin_path]).map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let arrived = to.join(&name);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !arrived.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(std::fs::read(&arrived).ok().as_deref(), Some(&b"drop me"[..]), "restored under its own name");
        assert!(!list().unwrap().iter().any(|i| i.name == name), "it left the bin");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Issue 870: deleting items from the bin opens no window of the shell's engine. Its progress window, owned by ours, came up
    /// empty and frozen (the engine runs on the shell thread, which does not paint while it works) and took the foreground.
    /// Changes the user's bin (one file of this test goes in and is deleted), so it runs only when asked.
    #[test]
    #[ignore = "uses the real shell engine and the user's bin"]
    fn deleting_from_the_bin_opens_no_progress_window() {
        let dir = std::env::temp_dir().join(format!("rf-bindel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("rf-bindel-{}.txt", std::process::id());
        std::fs::write(dir.join(&name), b"delete me").unwrap();
        crate::fileops::delete(&[dir.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        let key = rf_core::recycle_bin::key_of(&item.parsing_path);
        let (r, seen) = crate::fileops::probe::engine_windows_during(move || {
            crate::sta::call(std::time::Duration::from_secs(60), move || delete_by_keys(&[key])).map(|r| r.map_err(|e| format!("{e:#}")))
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r, Some(Ok(())));
        assert!(!list().unwrap().iter().any(|i| i.name == name), "it left the bin");
        assert!(!crate::fileops::probe::opened(&seen, "OperationStatusWindow"), "the engine showed its progress window: {seen:?}");
    }

    /// Cut in the bin, paste into a folder: the item arrives there under its own name and leaves the bin. Changes the user's bin
    /// (one file of this test goes in and out), so it runs only when asked: `cargo test -p rf-win --lib cut_from_the_bin -- --ignored`.
    #[test]
    #[ignore]
    fn cut_from_the_bin_and_paste_restores_it_there() {
        let root = std::env::temp_dir().join(format!("rf-bincut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let name = format!("rf-bincut-{}.txt", std::process::id());
        std::fs::write(from.join(&name), b"cut me").unwrap();
        crate::fileops::delete(&[from.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        // (on the shell thread, as the app does: the clipboard wants a thread that pumps messages)
        let (ctx, crx) = std::sync::mpsc::channel();
        crate::sta::run(move |_| {
            let _ = ctx.send(cut(&[item]).map_err(|e| format!("{e:#}")));
        });
        crx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let target = crate::ctxmenu::ShellTarget::Background(to.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let _ = tx.send(crate::ctxmenu::invoke_verb(owner, &target, "paste", (0, 0)).map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let landed = to.join(&name);
        for _ in 0..50 {
            if landed.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(landed.exists(), "pasted under its own name");
        assert_eq!(std::fs::read(&landed).unwrap(), b"cut me");
        assert!(!list().unwrap().iter().any(|i| i.name == name), "gone from the bin");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Hundreds of items deleted from the bin as the page does, with no second question from the shell (issue 870: the verb asked
    /// again and waited for a click; this route ends in well under a second). Changes the user's bin (its own files go in and out),
    /// so it runs only when asked: `cargo test -p rf-win --lib many_deleted_from_the_bin -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn many_deleted_from_the_bin_at_once() {
        let root = std::env::temp_dir().join(format!("rf-binmany-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tag = format!("rf-binmany-{}-", std::process::id());
        let files: Vec<std::path::PathBuf> = (0..300).map(|i| root.join(format!("{tag}{i}.txt"))).collect();
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        crate::fileops::delete(&files, false).unwrap();
        let all = list().unwrap();
        let keys: Vec<String> = all.iter().filter(|i| i.name.starts_with(&tag)).map(|i| rf_core::recycle_bin::key_of(&i.parsing_path)).collect();
        eprintln!("{} in the bin, {} of them ours; deleting", all.len(), keys.len());
        let t = std::time::Instant::now();
        let r = rf_core::recycle_bin::BinBackend::delete_keys(&ShellBin::new(&keys), &keys);
        eprintln!("delete_keys: {r:?} after {:?}", t.elapsed());
        let after = list().unwrap();
        eprintln!("{} in the bin after", after.len());
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(after.iter().filter(|i| i.name.starts_with(&tag)).count(), 0);
    }

    #[test]
    fn items_are_put_back_without_the_shell_and_missing_ones_are_counted() {
        let root = std::env::temp_dir().join(format!("rf-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // one in the bin with its record, one gone, one whose old place is taken, one into a folder that is gone too
        std::fs::write(bin.join("$RA1.txt"), b"a").unwrap();
        std::fs::write(bin.join("$IA1.txt"), b"info").unwrap();
        std::fs::write(bin.join("$RC3.txt"), b"c").unwrap();
        std::fs::create_dir_all(root.join("here")).unwrap();
        std::fs::write(root.join("here").join("c.txt"), b"new c").unwrap();
        std::fs::write(bin.join("$RD4.txt"), b"d").unwrap();
        let pairs = vec![
            (root.join("here").join("a.txt"), bin.join("$RA1.txt")),
            (root.join("here").join("b.txt"), bin.join("$RB2.txt")),
            (root.join("here").join("c.txt"), bin.join("$RC3.txt")),
            (root.join("gone").join("d.txt"), bin.join("$RD4.txt")),
        ];
        let r = restore_moved(&pairs, &|| false);
        assert_eq!(r.done, vec![pairs[0].clone(), pairs[3].clone()]);
        assert_eq!(r.gone, 1);
        assert_eq!(r.taken, vec![(root.join("here").join("c.txt"), bin.join("$RC3.txt"))]);
        assert_eq!(std::fs::read(root.join("here").join("a.txt")).unwrap(), b"a");
        assert!(!bin.join("$IA1.txt").exists(), "the record goes with it");
        assert_eq!(std::fs::read(root.join("gone").join("d.txt")).unwrap(), b"d", "its folder is made again");
        assert_eq!(std::fs::read(root.join("here").join("c.txt")).unwrap(), b"new c", "a taken place is left alone");
        // cancelled before the first item: nothing moves
        std::fs::write(bin.join("$RE5.txt"), b"e").unwrap();
        let r = restore_moved(&[(root.join("here").join("e.txt"), bin.join("$RE5.txt"))], &|| true);
        assert_eq!(r, Restored::default());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn info_works() {
        let (count, bytes) = info().unwrap();
        println!("recycle bin: {count} items, {bytes} bytes");
    }

    #[test]
    fn list_is_ok_and_consistent() {
        let items = list().unwrap();
        for i in &items {
            assert!(!i.parsing_path.is_empty() && !i.name.contains('\\'));
        }
        println!("{items:#?}");
    }

    /// The keys-only listing the deletion uses sees exactly the items the full listing sees (read-only; counts only).
    #[test]
    fn the_keys_only_listing_matches_the_full_one() {
        let mut full: Vec<String> = list().unwrap().iter().map(|i| rf_core::recycle_bin::key_of(&i.parsing_path)).collect();
        let mut keys = list_keys_only().unwrap();
        full.sort();
        keys.sort();
        assert_eq!(keys, full);
        println!("bin keys: {}", keys.len());
    }

    #[test]
    fn restore_empty_slice_is_noop() {
        restore(&[]).unwrap();
    }

    /// With no shell window the bin's verbs are refused before anything is looked up or invoked (the real bin is not touched).
    #[test]
    fn without_a_shell_restoring_and_deleting_in_the_bin_are_refused() {
        use crate::engine_guard::{NoShellEngine, Op, with_no_shell};
        let item = RecycleItem { name: "x".into(), original_location: String::new(), deleted_ms: 0, size: 0, parsing_path: "no-such-item".into(), is_dir: false };
        let e = with_no_shell(|| restore(&[item])).expect_err("refused");
        assert_eq!(e.downcast_ref::<NoShellEngine>().map(|n| n.op), Some(Op::RestoreFromBin));
        let e = with_no_shell(|| delete_by_keys(&["no-such-key".to_string()])).expect_err("refused");
        assert_eq!(e.downcast_ref::<NoShellEngine>().map(|n| n.op), Some(Op::DeleteFromBin));
    }

    #[test]
    fn permanent_bin_delete_notifies_shell_icon_on_completion_or_partial_abort() {
        let mut notified = false;
        super::finish_delete_items(false, || notified = true).unwrap();
        assert!(notified);

        let mut aborted_notified = false;
        let err = super::finish_delete_items(true, || aborted_notified = true).expect_err("aborted returns error");
        assert!(err.to_string().contains("cancelled"));
        assert!(aborted_notified);
        assert!(err.is::<rf_core::recycle_bin::DeleteCancelled>());

        let hr = windows::Win32::UI::Shell::COPYENGINE_E_USER_CANCELLED;
        let err = run_delete_passes(
            |_| Ok(Some(crate::fileops::DeleteArrayPass {
                aborted: false, failures: vec![hr], perform_err: Some(windows::core::Error::from_hresult(hr)),
            })),
            || {},
        ).unwrap_err();
        assert!(err.is::<rf_core::recycle_bin::DeleteCancelled>());
    }

    /// Issue #4819: normal Recycle Bin deletes stay strictly on the single quiet pass (keeping issue #870's silent flags),
    /// while access-denied / elevation-required failures retry remaining items with `FOFX_SHOWELEVATIONPROMPT`.
    #[test]
    fn bin_delete_retries_with_elevation_only_on_access_denied_or_elevation_required() {
        use windows::Win32::Foundation::E_FAIL;
        use windows::Win32::UI::Shell::{COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_REQUIRES_ELEVATION};
        use crate::fileops::DeleteArrayPass;

        // 1. Clean delete: only the quiet pass runs.
        let mut seen = Vec::new();
        let mut notified = false;
        run_delete_passes(
            |flags| {
                seen.push(flags);
                Ok(Some(DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
            },
            || notified = true,
        )
        .unwrap();
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS]);
        assert!(notified);

        // 2. Protected folder from ProgramData: quiet pass hits COPYENGINE_E_ACCESS_DENIED_SRC (and aborts),
        //    so a second pass runs with FOF_NOCONFIRMATION | FOFX_SHOWELEVATIONPROMPT (without FOF_NOERRORUI / FOF_SILENT).
        for rights_hr in [COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_REQUIRES_ELEVATION, windows::core::HRESULT(0x80070005_u32 as i32)] {
            let mut seen = Vec::new();
            let mut notified = false;
            run_delete_passes(
                |flags| {
                    seen.push(flags);
                    if seen.len() == 1 {
                        Ok(Some(DeleteArrayPass { aborted: true, failures: vec![rights_hr], perform_err: None }))
                    } else {
                        Ok(Some(DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
                    }
                },
                || notified = true,
            )
            .unwrap();
            assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS, BIN_DELETE_ELEVATE_FLAGS]);
            assert_eq!(BIN_DELETE_ELEVATE_FLAGS & FOF_NOERRORUI.0, 0);
            assert_eq!(BIN_DELETE_ELEVATE_FLAGS & FOF_SILENT.0, 0);
            assert_ne!(BIN_DELETE_ELEVATE_FLAGS & FOFX_SHOWELEVATIONPROMPT.0, 0);
            assert_ne!(BIN_DELETE_ELEVATE_FLAGS & FOF_NOCONFIRMATION.0, 0);
            assert!(notified);
        }

        // 3. User cancels the UAC prompt on the elevation pass: returns cancellation error and still notifies bin state.
        let mut seen = Vec::new();
        let mut notified = false;
        let err = run_delete_passes(
            |flags| {
                seen.push(flags);
                if seen.len() == 1 {
                    Ok(Some(DeleteArrayPass { aborted: true, failures: vec![COPYENGINE_E_ACCESS_DENIED_SRC], perform_err: None }))
                } else {
                    Ok(Some(DeleteArrayPass { aborted: true, failures: Vec::new(), perform_err: None }))
                }
            },
            || notified = true,
        )
        .expect_err("declined UAC must return cancelled");
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS, BIN_DELETE_ELEVATE_FLAGS]);
        assert!(err.to_string().contains("cancelled"));
        assert!(notified);

        // 4. Non-rights failure does NOT run an elevation pass and propagates the error.
        let mut seen = Vec::new();
        let mut notified = false;
        let err = run_delete_passes(
            |flags| {
                seen.push(flags);
                Ok(Some(DeleteArrayPass { aborted: false, failures: vec![E_FAIL], perform_err: Some(windows::core::Error::from(E_FAIL)) }))
            },
            || notified = true,
        )
        .expect_err("non-rights error propagates");
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS]);
        assert!(notified);
        let _ = err;
    }

    #[test]
    fn bin_work_is_one_at_a_time() {
        // Issue 5976: while one piece of bin work holds the lock, the next one cannot start. It can once the
        // first is done, so emptying and deleting picked items wait for each other instead of overlapping.
        // (asked from another thread: a mutex of Windows lets the thread that holds it in again)
        let free = || std::thread::spawn(|| super::BinWork::try_for(0).is_some()).join().unwrap();
        let first = super::BinWork::wait();
        assert!(first.is_some());
        assert!(!free());
        drop(first);
        // (another test may have it for a moment)
        assert!((0..100).any(|_| free() || { std::thread::sleep(std::time::Duration::from_millis(20)); false }));
    }

    #[test]
    fn checked_delete_never_treats_an_unavailable_drive_as_success() {
        use rf_core::recycle_bin::{BinBackend, delete_through};
        struct LostDrive {
            bin: ShellBin,
            calls: std::cell::Cell<usize>,
            missing: PathBuf,
        }
        impl BinBackend for LostDrive {
            fn list_keys(&self) -> anyhow::Result<Vec<String>> {
                if self.calls.get() == 0 {
                    self.bin.list_keys()
                } else {
                    keys_of_dirs(&[self.bin.dirs[0].clone(), self.missing.clone()])
                }
            }
            fn delete_keys(&self, _: &[String]) -> anyhow::Result<()> {
                self.calls.set(self.calls.get() + 1);
                Ok(())
            }
        }
        let root = std::env::temp_dir().join(format!("rf-verify-{}", std::process::id()));
        let a = root.join("a");
        let b = root.join("b");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let paths = [a.join("$RABCDEF.İ"), b.join("$RAAAAAA.txt")].map(|p| {
            std::fs::write(&p, b"data").unwrap();
            p.to_string_lossy().into_owned()
        });
        let fake = LostDrive { bin: ShellBin::new(&paths), calls: 0.into(), missing: root.join("unavailable") };
        assert_eq!(fake.bin.paths[&rf_core::recycle_bin::key_of(&paths[0])], paths[0]);
        let report = delete_through(&fake, &paths);
        assert!(report.unknown && report.error.is_some());
        assert_eq!((report.deleted, report.collateral, fake.calls.get()), (0, 0, 1));
        let unavailable = fake.missing.join("$RABCDEF.İ").to_string_lossy().into_owned();
        let before = LostDrive { bin: ShellBin::new(&[paths[0].clone(), unavailable]), calls: 0.into(), missing: fake.missing };
        let report = delete_through(&before, &paths);
        assert!(report.error.is_some());
        assert_eq!(before.calls.get(), 0);
        for p in paths {
            std::fs::remove_file(p).unwrap();
        }
        for d in [a, b, root] {
            std::fs::remove_dir(d).unwrap();
        }
    }

    #[test]
    fn record_links_use_the_directory_bit_without_following_the_target() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
        assert!(!directory_attribute(FILE_ATTRIBUTE_REPARSE_POINT.0));
        assert!(directory_attribute(FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0));
    }

    #[test]
    fn record_latest_uses_the_full_filetime_and_breaks_ties_in_listing_order() {
        let root = std::env::temp_dir().join(format!("rf-latest-time-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dirs = [root.join("first"), root.join("last")];
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("$Rtest"), b"data").unwrap();
        }
        let time = 133_000_000_000_000_000;
        let write = |i: usize, deleted| {
            let bytes = crate::fastrecycle::info_bytes(4, deleted, &format!(r"C:\item{i}"));
            std::fs::write(dirs[i].join("$Itest"), bytes).unwrap();
        };
        // The older item was written last. Both times round to the same millisecond.
        write(0, time + 1);
        write(1, time);
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item0");
        write(1, time + 1);
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item1");
        // A newer header with a truncated path must not displace a valid pair.
        let bytes = crate::fastrecycle::info_bytes(4, time + 2, r"C:\broken");
        std::fs::write(dirs[1].join("$Itest"), &bytes[..24]).unwrap();
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item0");
        for dir in &dirs {
            std::fs::remove_file(dir.join("$Itest")).unwrap();
            std::fs::remove_file(dir.join("$Rtest")).unwrap();
            std::fs::remove_dir(dir).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn record_icons_and_restore_last_require_an_intact_pair() {
        let root = std::env::temp_dir().join(format!("rf-latest-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dirs = [root.join("a"), root.join("b")];
        for d in &dirs {
            std::fs::create_dir(d).unwrap();
        }
        let write = |drive: usize, suffix: &str, when: u64| {
            let bytes = crate::fastrecycle::info_bytes(1, 133_000_000_000_000_000 + when * 10_000, &format!(r"C:\{suffix}"));
            std::fs::write(dirs[drive].join(format!("$I{suffix}")), bytes).unwrap();
        };
        write(0, "orphan", 3);
        std::fs::write(dirs[0].join("$Ibad"), b"invalid").unwrap();
        std::fs::write(dirs[0].join("$Rbad"), b"data").unwrap();
        assert_eq!(has_records(&dirs), Some(false));
        assert_eq!(latest_in(&dirs).unwrap(), None);
        write(1, "new", 2);
        std::fs::write(dirs[1].join("$Rnew"), b"data").unwrap();
        assert_eq!(has_records(&dirs), Some(true));
        write(0, "old", 1);
        std::fs::write(dirs[0].join("$Rold"), b"data").unwrap();
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "new");
        assert!(latest_in(&[dirs[0].clone(), root.join("missing")]).is_err());
        for file in ["$Iorphan", "$Ibad", "$Rbad", "$Iold", "$Rold"] {
            std::fs::remove_file(dirs[0].join(file)).unwrap();
        }
        for file in ["$Inew", "$Rnew"] {
            std::fs::remove_file(dirs[1].join(file)).unwrap();
        }
        for d in &dirs {
            std::fs::remove_dir(d).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    /// A record reads back as what was written for it, in both formats Windows uses; anything else is not a record.
    #[test]
    fn a_record_reads_back_as_it_was_written_and_older_ones_too() {
        let bytes = crate::fastrecycle::info_bytes(78_391, 133_000_000_000_000_000, r"D:\a\b\c.o");
        assert_eq!(parse_info_record(&bytes), Some(InfoRecord { size: 78_391, deleted: 133_000_000_000_000_000, original: r"D:\a\b\c.o".into() }));

        // version 1: no length, the path always takes 260 characters
        let mut v1 = 1u64.to_le_bytes().to_vec();
        v1.extend_from_slice(&7u64.to_le_bytes());
        v1.extend_from_slice(&9u64.to_le_bytes());
        let mut path: Vec<u16> = r"C:\eski.txt".encode_utf16().collect();
        path.resize(260, 0);
        for u in path {
            v1.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse_info_record(&v1), Some(InfoRecord { size: 7, deleted: 9, original: r"C:\eski.txt".into() }));

        // not records
        assert_eq!(parse_info_record(&[]), None);
        assert_eq!(parse_info_record(&bytes[..20]), None, "shorter than a header");
        let mut other_version = bytes.clone();
        other_version[0] = 3;
        assert_eq!(parse_info_record(&other_version), None, "a version this does not know");
        let mut lying_length = bytes.clone();
        lying_length[24] = 200;
        assert_eq!(parse_info_record(&lying_length), None, "says the path is longer than the file");
        let mut no_path = 2u64.to_le_bytes().to_vec();
        no_path.extend_from_slice(&0u64.to_le_bytes());
        no_path.extend_from_slice(&0u64.to_le_bytes());
        no_path.extend_from_slice(&1u32.to_le_bytes());
        no_path.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse_info_record(&no_path), None, "says nothing about where the item came from");
    }

    /// The items of a bin folder are listed from their records, a batch at a time, as the shell's listing would show them.
    /// Issue 5185: one drive after another, a sleeping drive kept back the rows of the ones that answer at once.
    #[test]
    fn a_slow_drive_does_not_hold_the_rows_of_the_others() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let row = |name: &str| RecycleItem { name: name.into(), original_location: String::new(), deleted_ms: 0, size: 0, parsing_path: String::new(), is_dir: false };
        let awake = std::sync::Arc::new(AtomicBool::new(false));
        let gate = awake.clone();
        let read = move |l: char, stop: &dyn Fn() -> bool, rows: &mut dyn FnMut(Vec<RecycleItem>)| {
            while l == 'A' && !gate.load(Ordering::SeqCst) && !stop() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            rows(vec![row(&l.to_string())]);
            DriveRead { listing: Listing { skipped: 1, errors: 0 }, found: true, complete: l != 'A' }
        };
        let read = std::sync::Arc::new(read);
        let mut seen = Vec::new();
        // (drive A sleeps until B's row is on the page)
        let whole = read_drives(&['A', 'B'], read.clone(), &|| false, &mut |rows| {
            seen.extend(rows.into_iter().map(|r| r.name));
            awake.store(true, Ordering::SeqCst);
        });
        assert_eq!(seen, ["B", "A"]);
        assert!(whole.found && !whole.complete && whole.listing.skipped == 2);
        // a page that was left does not wait for the drive
        awake.store(false, Ordering::SeqCst);
        read_drives(&['A'], read, &|| true, &mut |_| panic!("nothing is shown after a cancel"));
    }

    #[test]
    fn the_items_of_a_bin_folder_are_listed_from_their_records() {
        let root = std::env::temp_dir().join(format!("rf-binrecords-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let record = |rest: &str, size: u64, deleted: u64, original: &str| {
            std::fs::write(bin.join(format!("$I{rest}")), crate::fastrecycle::info_bytes(size, deleted, original)).unwrap();
        };
        record("AAAAAA.txt", 1234, 133_000_000_000_000_000, r"D:\İş\rapor.txt");
        std::fs::write(bin.join("$RAAAAAA.txt"), b"x").unwrap();
        record("BBBBBB", 0, 133_000_000_001_000_000, r"C:\klasör");
        std::fs::create_dir_all(bin.join("$RBBBBBB")).unwrap();
        // a record whose item is gone is not listed (the shell does not show it either), and one that is no record at all
        record("CCCCCC.txt", 5, 0, r"C:\gone.txt");
        std::fs::write(bin.join("$IDDDDDD.txt"), b"not a record").unwrap();
        std::fs::write(bin.join("$RDDDDDD.txt"), b"x").unwrap();

        let mut batches: Vec<Vec<RecycleItem>> = Vec::new();
        let unreadable = list_records(&[bin.clone()], 1, &|| false, &mut |b| batches.push(b));
        assert_eq!(unreadable.skipped, 2, "the record without its item and the one that is no record");
        assert_eq!(batches.len(), 2, "one item in a batch");
        let items: Vec<&RecycleItem> = batches.iter().flatten().collect();
        assert_eq!(items.len(), 2);

        let file = items.iter().find(|i| i.name == "rapor.txt").expect("the file");
        assert_eq!(file.original_location, r"D:\İş");
        assert_eq!(file.size, 1234);
        assert_eq!(file.deleted_ms, rf_core::format::filetime_to_unix_ms(133_000_000_000_000_000));
        assert_eq!(file.parsing_path, bin.join("$RAAAAAA.txt").to_string_lossy());
        assert!(!file.is_dir);

        let folder = items.iter().find(|i| i.name == "klasör").expect("the folder");
        assert_eq!(folder.original_location, r"C:\", "the root of a drive keeps its backslash");
        assert!(folder.is_dir);
        assert_eq!(folder.parsing_path, bin.join("$RBBBBBB").to_string_lossy());

        // asked to stop before the first item: nothing is handed over
        let calls = std::cell::Cell::new(0);
        let mut none: Vec<Vec<RecycleItem>> = Vec::new();
        let _ = list_records(&[bin.clone()], 10, &|| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        }, &mut |b| none.push(b));
        assert!(none.is_empty(), "cancelled before the first item was handed over");

        // a folder that is not there holds nothing, and one without records is empty
        assert_eq!(has_records(&[bin.clone()]), Some(true), "it has records");
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(has_records(&[empty.clone()]), Some(false), "a folder without records is an empty bin");
        assert_eq!(has_records(&[empty.clone(), root.join("no-such-folder")]), None);
        assert_eq!(has_records(&[empty, bin.clone()]), Some(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn checking_an_empty_bin_keeps_unpaired_data_and_ignores_loose_records() {
        let dir = std::env::temp_dir().join(format!("rf-empty-check-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dirs = std::slice::from_ref(&dir);
        std::fs::write(dir.join("$IAAAAAA"), b"info").unwrap();
        assert!(check_empty_storage(dirs, true).is_ok());
        assert!(check_empty_storage(dirs, false).is_ok(), "an unreadable drive alone does not mean emptying failed");
        let folder = dir.join("$RBBBBBB");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), b"kept").unwrap();
        assert!(check_empty_storage(dirs, true).is_err());
        assert!(check_empty_storage(dirs, false).is_err(), "still check the drives we could read");
        assert_eq!(std::fs::read(folder.join("file")).unwrap(), b"kept");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(check_empty_storage(dirs, true).is_err());
    }

    /// The keys of a bin folder are its `$R` entries (the items, not their records), and a missing folder fails verification.
    #[test]
    fn the_keys_of_a_bin_folder_are_its_items() {
        let root = std::env::temp_dir().join(format!("rf-binkeys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("$RAAAAAA.txt"), b"x").unwrap();
        std::fs::write(bin.join("$IAAAAAA.txt"), b"info").unwrap();
        std::fs::create_dir_all(bin.join("$RBBBBBB")).unwrap();

        let mut keys = keys_of_dirs(&[bin.clone()]).unwrap();
        keys.sort();
        let mut wanted = vec![
            rf_core::recycle_bin::key_of(&bin.join("$RAAAAAA.txt").to_string_lossy()),
            rf_core::recycle_bin::key_of(&bin.join("$RBBBBBB").to_string_lossy()),
        ];
        wanted.sort();
        assert_eq!(keys, wanted);
        assert!(keys_of_dirs(&[root.join("no-such-folder")]).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An item of the bin is found from its key alone, with nothing listed (issue 2113): the key the page holds is enough to read
    /// the item and to delete it for good, and a key the bin does not have is not found. Changes the user's bin (one file of this
    /// test goes in and is deleted), so it runs only when asked:
    /// `cargo test -p rf-win --lib found_by_its_key -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn an_item_is_found_by_its_key_without_listing_the_bin() {
        let dir = std::env::temp_dir().join(format!("rf-binkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("rf-binkey-{}.txt", std::process::id());
        std::fs::write(dir.join(&name), b"find me").unwrap();

        // (what is in the bin's folders that was not there before is the item; its key is what the page holds)
        let dirs = user_dirs().unwrap().0;
        let before: HashSet<String> = keys_of_dirs(&dirs).unwrap().into_iter().collect();
        crate::fileops::delete(&[dir.join(&name)], false).unwrap();
        let key = keys_of_dirs(&dirs).unwrap().into_iter().find(|k| !before.contains(k)).expect("the file is in the bin");
        let not_there = "c:\\$recycle.bin\\no-such-user\\$rnosuchitem.txt".to_string();

        let (tx, rx) = std::sync::mpsc::channel();
        let (k, g, n) = (key.clone(), not_there.clone(), name.clone());
        crate::sta::run(move |_| {
            let out = (|| -> anyhow::Result<std::time::Duration> {
                let folder = bin_folder()?;
                let t = std::time::Instant::now();
                let found = find_by_keys(&folder, &[k.clone(), g.clone()])?;
                let took = t.elapsed();
                let names: Vec<String> = found.iter().map(|p| rf_core::recycle_bin::key_of(&display_name(&folder, p.0, SHGDN_FORPARSING))).collect();
                anyhow::ensure!(names.contains(&k), "the item asked for was not found");
                anyhow::ensure!(!names.contains(&g), "an item that is not in the bin was found");
                let items = items_by_keys(&[k.clone()])?;
                anyhow::ensure!(items.len() == 1 && items[0].name == n && rf_core::recycle_bin::key_of(&items[0].parsing_path) == k, "read back as the one item: {items:?}");
                delete_by_keys(&[k])?;
                Ok(took)
            })();
            let _ = tx.send(out.map_err(|e| format!("{e:#}")));
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(180)).unwrap();
        eprintln!("found by its key, read back and deleted: {r:?}");
        let _ = std::fs::remove_dir_all(&dir);
        r.unwrap();
        assert!(!keys_of_dirs(&user_dirs().unwrap().0).unwrap().contains(&key), "it left the bin");
    }
}
