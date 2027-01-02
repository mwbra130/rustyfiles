//! Native Explorer context menu (IContextMenu), shown from the shell STA thread.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_POINTER, HWND, LPARAM, LRESULT, POINT, PROPERTYKEY, ERROR_NOT_FOUND, WPARAM};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{IDataObject, CoTaskMemFree, IPersist, IPersist_Impl, IServiceProvider, IServiceProvider_Impl};
use windows::Win32::UI::Shell::{CM_COLUMNINFO, CM_ENUM_FLAGS, FVM_DETAILS, IColumnManager, IColumnManager_Impl, IPersistIDList, IPersistIDList_Impl, SHGetIDListFromObject};
use windows::Win32::System::Ole::IObjectWithSite;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CMF_ASYNCVERBSTATE, CMF_CANRENAME, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE,
    CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, FOLDERVIEWMODE, FVTEXTTYPE, GCS_VERBW, IContextMenu, IContextMenu2, IContextMenu3, IFolderView, IFolderView2,
    FOLDERID_Desktop, IFolderView2_Impl, IFolderView_Impl, ILFindLastID, IShellFolder, IShellItem, IShellItemArray, SHBindToObject, SHCreateItemFromIDList,
    SHCreateShellItemArrayFromShellItem, SHGetDesktopFolder, SHGetKnownFolderIDList, SHParseDisplayName, SORTCOLUMN, SORTDIRECTION, SORT_ASCENDING, SORT_DESCENDING, SVGIO_SELECTION, SVGIO_TYPE_MASK, _SVGIO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetForegroundWindow, GetWindowThreadProcessId, HMENU, InsertMenuW, IsWindowVisible,
    MF_BYPOSITION, MF_GRAYED, MF_SEPARATOR, MF_STRING, PostMessageW, SW_SHOWNORMAL, SendNotifyMessageW, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NCACTIVATE, WM_NULL,
};
use windows::core::{BOOL, GUID, IUnknownImpl, Interface, PCSTR, PCWSTR, PSTR, implement};

use crate::sta::MENU_HOOK;

const CMIC_MASK_UNICODE: u32 = 0x4000;
use crate::wide::wide;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuOutcome {
    Dismissed,
    /// User chose "Rename": the app should start inline rename.
    Rename,
    /// A shell verb ran (e.g. "delete", "copy", "properties", or a handler without a verb).
    Invoked(String),
    /// One of the app's own items (see `ExtraItem`) was chosen.
    Custom(u32),
    /// "Open file location" on a shortcut whose target is a file or folder on disk: the app shows that target in its own window.
    /// The shell's own command was NOT run: it opens File Explorer itself, which the Explorer catch then closes, so File Explorer
    /// flashed up for a moment before rustyfiles (Discord, 2026-12-07).
    OpenLocation(PathBuf),
    /// "New > Folder" of the shell's own New menu, chosen in a folder's menu that the app has its own rows for. The shell's command
    /// was NOT run: it makes the folder but has no list of ours to open a rename box in, so the app makes it (issue 2544: with the
    /// classic Windows menu, a new folder from the right-click New menu came without its name box).
    NewFolder,
    /// An item of the shell's own New menu that makes a file ("New > Text Document", a Word document...), chosen in a folder's menu
    /// that the app has its own rows for. Windows' command ran and made the file named here, but it has no list of ours to open a
    /// rename box in, so the app opens its own (issue 2544: New > Folder did, New > Text Document did not).
    NewFile(PathBuf),
}

/// App-provided entries shown above the shell's items. `id` is returned in `MenuOutcome::Custom`.
#[derive(Debug, Clone)]
pub struct ExtraItem {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
}

/// Folder background commands that Windows also offers under New (issue 7936).
pub const MENU_NEW_FOLDER: u32 = 5;
pub const MENU_NEW_TEXT: u32 = 6;

/// A row of a submenu of our own ([`ExtraSub`]).
#[derive(Debug, Clone)]
pub enum SubRow {
    Separator,
    /// `id` is returned in `MenuOutcome::Custom`, as an [`ExtraItem`]'s.
    Item { id: u32, label: String, enabled: bool, mark: SubMark },
    Sub(ExtraSub),
}

/// What stands in front of a submenu's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubMark {
    None,
    /// The chosen one of a group.
    Dot,
    /// A switch that is on.
    Check,
}

/// A submenu of our own, above everything else in a folder's Windows menu: the desktop's "View" and "Sort by", which in Windows are
/// Explorer's desktop view's and not the folder's, so the menu the shell gives us comes without them.
#[derive(Debug, Clone)]
pub struct ExtraSub {
    pub label: String,
    pub rows: Vec<SubRow>,
}

/// A caller-supplied predicate for the shell's visible row labels. The app supplies its own
/// command-key normalization; rf-win does not know about the app's settings.
pub type HiddenLabelFilter = dyn Fn(&str) -> bool + Send;

const EXTRA_BASE: u32 = 0x9000;

pub(crate) struct Pidl(pub(crate) *mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

pub(crate) fn parse(path: &Path) -> anyhow::Result<Pidl> {
    crate::fileops::refuse_look_alike(path)?;
    let w = crate::wide::shell_name(path);
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    match unsafe { SHParseDisplayName(PCWSTR(w.as_ptr()), None, &mut pidl, 0, None) } {
        Ok(()) => Ok(Pidl(pidl)),
        // a phone's item the shell does not parse back (issue 221): found by walking down to it
        Err(_) if crate::shellfolder::is_namespace_name(&path.to_string_lossy()) => Ok(Pidl(crate::shellfolder::id_list(&path.to_string_lossy())?)),
        Err(e) => Err(e.into()),
    }
}

fn folder(path: &Path) -> anyhow::Result<IShellFolder> {
    let pidl = parse(path)?;
    Ok(unsafe { SHBindToObject::<_, _, IShellFolder>(None, pidl.0, None)? })
}

fn menu_for_items(owner: HWND, items: &[PathBuf]) -> anyhow::Result<IContextMenu> {
    // A network share (`\\server\share`) or a drive root has no `Path::parent`, and through the folder there was then no menu at all
    // ("no parent"): the share's menu had no "Show more options" and no "Map network drive…" (issue 4689). One goes through its parent
    // in the shell (the server, This PC), several through the desktop with their full ID lists.
    let Some(parent) = items.first().and_then(|p| p.parent()) else {
        return if items.len() == 1 { menu_for_one(owner, &items[0]) } else { menu_across_folders(owner, items) };
    };
    if items.iter().all(|p| p.parent() == Some(parent)) {
        match ui_object_for_items(owner, items) {
            Ok(cm) => return Ok(cm),
            // The signed-in user's profile folder (C:\Users\<name>) is parsed into Windows' own "user files" namespace, not as a
            // child of C:\Users, and that folder refuses the foreign ID (E_INVALIDARG: no menu at all, issue 801). The item through
            // its real parent, or several through the desktop, as below.
            Err(e) if items.len() == 1 => {
                log::debug!("context menu through the folder: {e}; through the item's own parent");
                return menu_for_one(owner, &items[0]);
            }
            Err(e) => log::debug!("context menu through the folder: {e}; through the desktop"),
        }
    }
    // Items of several folders: the desktop's own menu for full ID lists knows no file type, so it had only the rows every file
    // gets (issue 743, 1.0.7: two PDFs from two folders lost WPS's "PDF merge"; two pictures lost Rotate and the editors). The
    // default menu is built here with the FIRST item's associations, as File Explorer's search results do; the handlers still get
    // every item, through the desktop's data object of the full ID lists.
    match menu_across_folders(owner, items) {
        Ok(cm) => Ok(cm),
        Err(e) => {
            log::debug!("context menu across folders with associations: {e}; the plain one");
            ui_object_for_items(owner, items)
        }
    }
}

fn menu_across_folders(owner: HWND, items: &[PathBuf]) -> anyhow::Result<IContextMenu> {
    use std::mem::ManuallyDrop;
    use windows::Win32::UI::Shell::{DEFCONTEXTMENU, IQueryAssociations, SHBindToParent, SHCreateDefaultContextMenu, SHGetDesktopFolder};
    let abs: Vec<Pidl> = items.iter().map(|p| parse(p)).collect::<anyhow::Result<_>>()?;
    let assoc: IQueryAssociations = unsafe {
        let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
        let sf: IShellFolder = SHBindToParent(abs[0].0, Some(&mut last))?;
        sf.GetUIObjectOf(owner, &[last as *const ITEMIDLIST], None)?
    };
    let desktop = unsafe { SHGetDesktopFolder()? };
    let mut full: Vec<*mut ITEMIDLIST> = abs.iter().map(|p| p.0).collect();
    let mut dcm = DEFCONTEXTMENU {
        hwnd: owner,
        pcmcb: ManuallyDrop::new(None),
        pidlFolder: std::ptr::null_mut(),
        psf: ManuallyDrop::new(Some(desktop)),
        cidl: full.len() as u32,
        apidl: full.as_mut_ptr(),
        punkAssociationInfo: ManuallyDrop::new(Some(assoc.cast()?)),
        cKeys: 0,
        aKeys: std::ptr::null(),
    };
    // SAFETY: `dcm` and the ID lists it points at (`abs`, `full`) live until the call returns; the menu keeps its own references.
    let cm = unsafe { SHCreateDefaultContextMenu::<IContextMenu>(&dcm) };
    unsafe {
        ManuallyDrop::drop(&mut dcm.psf);
        ManuallyDrop::drop(&mut dcm.punkAssociationInfo);
    }
    Ok(cm?)
}

/// The shell's object (`IContextMenu`, `IDataObject`, …) for `items`. Items of one folder go through that folder, with their own
/// names. Items of several folders (search and tag results) go through the desktop folder with their full ID lists, as File
/// Explorer's own search results do: through the first item's folder, each was taken by its NAME there, so two files of the same
/// name in two folders became that folder's one file twice, and the others were left out (issue 743: a PDF merge given two same-named
/// PDFs from two folders got only one).
fn ui_object_for_items<T: Interface>(owner: HWND, items: &[PathBuf]) -> anyhow::Result<T> {
    anyhow::ensure!(!items.is_empty(), "no items");
    let parent = items[0].parent().ok_or_else(|| anyhow::anyhow!("no parent"))?;
    let abs: Vec<Pidl> = items.iter().map(|p| parse(p)).collect::<anyhow::Result<_>>()?;
    if items.iter().all(|p| p.parent() == Some(parent)) {
        let sf = folder(parent)?;
        let children: Vec<*const ITEMIDLIST> = abs.iter().map(|p| unsafe { ILFindLastID(p.0) as *const _ }).collect();
        return Ok(unsafe { sf.GetUIObjectOf(owner, &children, None)? });
    }
    let desktop = unsafe { windows::Win32::UI::Shell::SHGetDesktopFolder()? };
    let full: Vec<*const ITEMIDLIST> = abs.iter().map(|p| p.0 as *const _).collect();
    Ok(unsafe { desktop.GetUIObjectOf(owner, &full, None)? })
}

/// The shell's data object for `items` (their `CF_HDROP`, the shell's own formats): what an
/// `IAssocHandler::Invoke` (see `crate::openwith`) and a context menu are built from. Call on a
/// shell STA thread.
pub fn data_object_for(items: &[PathBuf]) -> anyhow::Result<IDataObject> {
    ui_object_for_items(HWND::default(), items)
}

/// Bound through the item's real parent in the shell namespace, so drive roots (`C:\`,
/// parent = "This PC") work too.
fn menu_for_one(owner: HWND, item: &Path) -> anyhow::Result<IContextMenu> {
    let abs = parse(item)?;
    let mut last: *mut ITEMIDLIST = std::ptr::null_mut();
    let sf: IShellFolder = unsafe { windows::Win32::UI::Shell::SHBindToParent(abs.0, Some(&mut last))? };
    let children = [last as *const ITEMIDLIST];
    Ok(unsafe { sf.GetUIObjectOf(owner, &children, None)? })
}

/// Minimal site given to a folder background's `IContextMenu` (`menu_for_background`).
///
/// WHY (issue 837): when Windows initializes or invokes a cascading background verb (`SubCommands=""`
/// with a nested `shell` key, `ExtendedSubCommandsKey`, CommandStore lists, or "Give access to"),
/// `CRegistryVerbsContextMenu` asks its site for `IFolderView` and reads `Items(SVGIO_SELECTION,
/// IID_IShellItemArray)` to get the folder the command applies to. Without a site, `WM_INITMENUPOPUP`
/// leaves the submenu empty — the Fluent menu drops the parent entry and Shift+right-click cannot
/// expand it.
///
/// Issue 2098: the Photos verb also reads the folder from the view (`IPersistIDList`) and its columns (`IColumnManager`) to build
/// the view items folder Photos walks. A view that lacks either gets no such folder and Photos lists the files in its own order.
#[implement(IServiceProvider, IFolderView, IFolderView2, IPersistIDList, IColumnManager, Agile = false)]
struct BackgroundSite {
    folder: IShellFolder,
    folder_item: IShellItem,
    selection_item: IShellItem,
    sort: Option<(PROPERTYKEY, bool)>,
}

/// The shell direction for a list order. Pure.
fn sort_direction(ascending: bool) -> SORTDIRECTION {
    if ascending { SORT_ASCENDING } else { SORT_DESCENDING }
}

impl IServiceProvider_Impl for BackgroundSite_Impl {
    fn QueryService(&self, guidservice: *const GUID, riid: *const GUID, ppvobject: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        if guidservice.is_null() || riid.is_null() || ppvobject.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppvobject = std::ptr::null_mut();
            if *guidservice == IFolderView::IID || *guidservice == IFolderView2::IID {
                let fv: IFolderView2 = self.to_interface();
                return fv.query(riid, ppvobject).ok();
            }
        }
        Err(E_NOINTERFACE.into())
    }
}

impl IFolderView_Impl for BackgroundSite_Impl {
    fn GetCurrentViewMode(&self) -> windows::core::Result<u32> { Ok(FVM_DETAILS.0 as u32) }
    fn SetCurrentViewMode(&self, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetFolder(&self, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppv = std::ptr::null_mut();
            if *riid == IShellItem::IID {
                return self.folder_item.query(riid, ppv).ok();
            }
            self.folder.query(riid, ppv).ok()
        }
    }
    fn Item(&self, _: i32) -> windows::core::Result<*mut ITEMIDLIST> { Err(E_NOTIMPL.into()) }
    fn ItemCount(&self, _: &_SVGIO) -> windows::core::Result<i32> { Err(E_NOTIMPL.into()) }
    fn Items(&self, uflags: &_SVGIO, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> windows::core::Result<()> {
        if riid.is_null() || ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *ppv = std::ptr::null_mut();
            if (uflags.0 & SVGIO_TYPE_MASK.0) == SVGIO_SELECTION.0 && *riid == IShellItemArray::IID {
                let arr: IShellItemArray = SHCreateShellItemArrayFromShellItem(&self.selection_item)?;
                return arr.query(riid, ppv).ok();
            }
        }
        Err(E_NOTIMPL.into())
    }
    fn GetSelectionMarkedItem(&self) -> windows::core::Result<i32> { Err(E_NOTIMPL.into()) }
    fn GetFocusedItem(&self) -> windows::core::Result<i32> { Err(E_NOTIMPL.into()) }
    fn GetItemPosition(&self, _: *const ITEMIDLIST) -> windows::core::Result<POINT> { Err(E_NOTIMPL.into()) }
    fn GetSpacing(&self, _: *mut POINT) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetDefaultSpacing(&self) -> windows::core::Result<POINT> { Err(E_NOTIMPL.into()) }
    fn GetAutoArrange(&self) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SelectItem(&self, _: i32, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SelectAndPositionItems(&self, _: u32, _: *const *const ITEMIDLIST, _: *const POINT, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
}

/// The sort half of the site. Issue 2098: a packaged app opened through the shell verb asks the site for the folder view and builds its neighbouring files query from the sort columns. Without this answer Photos lists the folder in its own order and a descending list walks backwards.
impl IFolderView2_Impl for BackgroundSite_Impl {
    fn SetGroupBy(&self, _: *const PROPERTYKEY, _: BOOL) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    /// Issue 2098: `pfAscending` is optional, and the Photos verb passes null for it while it builds the view items folder.
    fn GetGroupBy(&self, pkey: *mut PROPERTYKEY, pfascending: *mut BOOL) -> windows::core::Result<()> {
        if pkey.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *pkey = PROPERTYKEY::default();
            if !pfascending.is_null() {
                *pfascending = BOOL(1);
            }
        }
        Ok(())
    }
    fn SetViewProperty(&self, _: *const ITEMIDLIST, _: *const PROPERTYKEY, _: *const PROPVARIANT) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetViewProperty(&self, _: *const ITEMIDLIST, _: *const PROPERTYKEY) -> windows::core::Result<PROPVARIANT> { Err(E_NOTIMPL.into()) }
    fn SetTileViewProperties(&self, _: *const ITEMIDLIST, _: &PCWSTR) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SetExtendedTileViewProperties(&self, _: *const ITEMIDLIST, _: &PCWSTR) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SetText(&self, _: FVTEXTTYPE, _: &PCWSTR) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SetCurrentFolderFlags(&self, _: u32, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetCurrentFolderFlags(&self) -> windows::core::Result<u32> { Ok(0) }
    fn GetSortColumnCount(&self) -> windows::core::Result<i32> { Ok(i32::from(self.sort.is_some())) }
    fn SetSortColumns(&self, _: *const SORTCOLUMN, _: i32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetSortColumns(&self, rgsortcolumns: *mut SORTCOLUMN, ccolumns: i32) -> windows::core::Result<()> {
        let Some((propkey, ascending)) = self.sort else { return Err(E_NOTIMPL.into()) };
        if rgsortcolumns.is_null() {
            return Err(E_POINTER.into());
        }
        if ccolumns < 1 {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            *rgsortcolumns = SORTCOLUMN { propkey, direction: sort_direction(ascending) };
        }
        Ok(())
    }
    fn GetItem(&self, _: i32, _: *const GUID, _: *mut *mut core::ffi::c_void) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetVisibleItem(&self, _: i32, _: BOOL) -> windows::core::Result<i32> { Err(E_NOTIMPL.into()) }
    /// The one selected item is index 0. Issue 2098: the Photos verb asks for it before it reads the folder and its order.
    fn GetSelectedItem(&self, istart: i32) -> windows::core::Result<i32> {
        selected_from(istart).map_err(windows::core::Error::from)
    }
    fn GetSelection(&self, _: BOOL) -> windows::core::Result<IShellItemArray> {
        unsafe { SHCreateShellItemArrayFromShellItem(&self.selection_item) }
    }
    fn GetSelectionState(&self, _: *const ITEMIDLIST) -> windows::core::Result<u32> { Err(E_NOTIMPL.into()) }
    fn InvokeVerbOnSelection(&self, _: &PCSTR) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn SetViewModeAndIconSize(&self, _: FOLDERVIEWMODE, _: i32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetViewModeAndIconSize(&self, pviewmode: *mut FOLDERVIEWMODE, piimagesize: *mut i32) -> windows::core::Result<()> {
        if pviewmode.is_null() || piimagesize.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *pviewmode = FVM_DETAILS;
            *piimagesize = 16;
        }
        Ok(())
    }
    fn SetGroupSubsetCount(&self, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetGroupSubsetCount(&self) -> windows::core::Result<u32> { Ok(0) }
    fn SetRedraw(&self, _: BOOL) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn IsMoveInSameFolder(&self) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn DoRename(&self) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
}

impl IPersist_Impl for BackgroundSite_Impl {
    fn GetClassID(&self) -> windows::core::Result<GUID> {
        unsafe { self.folder.cast::<IPersist>()?.GetClassID() }
    }
}

/// The folder the view shows. Issue 2098: the Photos verb builds the view items folder from this ID list.
impl IPersistIDList_Impl for BackgroundSite_Impl {
    fn SetIDList(&self, _: *const ITEMIDLIST) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetIDList(&self) -> windows::core::Result<*mut ITEMIDLIST> {
        unsafe { SHGetIDListFromObject(&self.folder_item) }
    }
}

/// The selected index at or after `istart` in a view whose only selected item is index 0: none past it (not found), and a negative
/// start is a wrong argument. Pure.
fn selected_from(istart: i32) -> Result<i32, windows::core::HRESULT> {
    match istart {
        0 => Ok(0),
        i if i < 0 => Err(E_INVALIDARG),
        _ => Err(ERROR_NOT_FOUND.to_hresult()),
    }
}

/// System.ItemNameDisplay, the Name column.
const NAME_COLUMN: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 10 };

/// The columns of the view: the sort column first, then Name. Pure.
fn site_columns(sort: Option<(PROPERTYKEY, bool)>) -> Vec<PROPERTYKEY> {
    let mut columns = Vec::new();
    if let Some((key, _)) = sort {
        columns.push(key);
    }
    if !columns.contains(&NAME_COLUMN) {
        columns.push(NAME_COLUMN);
    }
    columns
}

/// Issue 2098: the Photos verb reads the view's columns while it builds the view items folder, and gives up on the folder (the open fails
/// with E_NOINTERFACE) when the view has no column manager.
impl IColumnManager_Impl for BackgroundSite_Impl {
    fn SetColumnInfo(&self, _: *const PROPERTYKEY, _: *const CM_COLUMNINFO) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetColumnInfo(&self, _: *const PROPERTYKEY, _: *mut CM_COLUMNINFO) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn GetColumnCount(&self, _: CM_ENUM_FLAGS) -> windows::core::Result<u32> { Ok(site_columns(self.sort).len() as u32) }
    fn GetColumns(&self, _: CM_ENUM_FLAGS, rgkeyorder: *mut PROPERTYKEY, ccolumns: u32) -> windows::core::Result<()> {
        if rgkeyorder.is_null() {
            return Err(E_POINTER.into());
        }
        for (i, key) in site_columns(self.sort).into_iter().take(ccolumns as usize).enumerate() {
            unsafe { *rgkeyorder.add(i) = key };
        }
        Ok(())
    }
    fn SetColumns(&self, _: *const PROPERTYKEY, _: u32) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
}

/// Clears a [`BackgroundSite`] we successfully attached via `SetSite` when the menu finishes.
struct AttachedSite(IObjectWithSite);
impl Drop for AttachedSite {
    fn drop(&mut self) {
        let _ = unsafe { self.0.SetSite(None) };
    }
}

/// The desktop itself, which is the root of everything the shell shows, and not the folder its files are in.
pub(crate) fn desktop_root() -> anyhow::Result<Pidl> {
    Ok(Pidl(unsafe { SHGetKnownFolderIDList(&FOLDERID_Desktop, 0, None)? }))
}

fn menu_for_background(owner: HWND, dir: &Path) -> anyhow::Result<(IContextMenu, Option<AttachedSite>)> {
    let pidl = parse(dir)?;
    let sf: IShellFolder = unsafe { SHBindToObject(None, pidl.0, None)? };
    background_menu_of(owner, pidl, sf)
}

/// The menu of the empty desktop. WHY not [`menu_for_background`] with the desktop's folder: some programs put their row only on the
/// desktop and look at what the menu is for. For the folder, NVIDIA App stayed away (issue 6696); measured with the same extensions,
/// Windows gives its row for the root and not for the folder.
fn menu_for_desktop(owner: HWND) -> anyhow::Result<(IContextMenu, Option<AttachedSite>)> {
    background_menu_of(owner, desktop_root()?, unsafe { SHGetDesktopFolder()? })
}

fn background_menu_of(owner: HWND, pidl: Pidl, sf: IShellFolder) -> anyhow::Result<(IContextMenu, Option<AttachedSite>)> {
    let cm: IContextMenu = unsafe { sf.CreateViewObject(owner)? };
    let mut attached = None;
    if let Ok(item) = unsafe { SHCreateItemFromIDList::<IShellItem>(pidl.0) }
        && let Ok(ows) = cm.cast::<IObjectWithSite>()
    {
        let site: IServiceProvider = BackgroundSite { folder: sf, folder_item: item.clone(), selection_item: item, sort: None }.into();
        if unsafe { ows.SetSite(&site) }.is_ok() {
            attached = Some(AttachedSite(ows));
        }
    }
    Ok((cm, attached))
}

/// Must be called on the shell STA thread (see `sta::run`) with its owner window.
pub fn show_for_items(
    owner: HWND,
    items: &[PathBuf],
    screen: (i32, i32),
    extended: bool,
    extra: &[ExtraItem],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    let target = ShellTarget::Items(items.into());
    let watch = crate::menuskip::watch(&target);
    let cm = menu_for_items(owner, items)?;
    run_menu(owner, &cm, watch, working_dir(&target).as_deref(), items, screen, extended, Place::Items, extra, &[], hidden)
}

/// Menu for one item (used by the sidebar).
pub fn show_for_one(
    owner: HWND,
    item: &Path,
    screen: (i32, i32),
    extended: bool,
    extra: &[ExtraItem],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    let target = ShellTarget::One(item.to_path_buf());
    let watch = crate::menuskip::watch(&target);
    let cm = menu_for_one(owner, item)?;
    // no inline rename from the sidebar
    run_menu(owner, &cm, watch, working_dir(&target).as_deref(), &[item.to_path_buf()], screen, extended, Place::Other, extra, &[], hidden)
}

/// Background (empty space) menu of a folder.
pub fn show_for_background(
    owner: HWND,
    dir: &Path,
    screen: (i32, i32),
    extended: bool,
    extra: &[ExtraItem],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    show_for_background_with(owner, dir, screen, extended, extra, &[], hidden)
}

/// [`show_for_background`] with submenus of our own at the top.
pub fn show_for_background_with(
    owner: HWND,
    dir: &Path,
    screen: (i32, i32),
    extended: bool,
    extra: &[ExtraItem],
    subs: &[ExtraSub],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    let watch = crate::menuskip::watch(&ShellTarget::Background(dir.to_path_buf()));
    let (cm, _site) = menu_for_background(owner, dir)?;
    run_menu(owner, &cm, watch, Some(dir), &[], screen, extended, Place::Other, extra, subs, hidden)
}

/// The empty desktop's classic menu, with rows and submenus of our own at the top; `dir` is the folder its commands run in.
pub fn show_for_desktop(
    owner: HWND,
    dir: &Path,
    screen: (i32, i32),
    extended: bool,
    extra: &[ExtraItem],
    subs: &[ExtraSub],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    let watch = crate::menuskip::watch(&ShellTarget::Desktop(dir.to_path_buf()));
    let (cm, _site) = menu_for_desktop(owner)?;
    run_menu(owner, &cm, watch, Some(dir), &[], screen, extended, Place::Desktop, extra, subs, hidden)
}

// ---------- the shell menu as data (rendered by the app's own Fluent menu) ----------

/// What a shell menu is built for.
#[derive(Debug, Clone)]
pub enum ShellTarget {
    /// Items of one folder (the selection).
    Items(std::sync::Arc<[PathBuf]>),
    /// A single item through its real parent (sidebar entries, drive roots).
    One(PathBuf),
    /// The empty area of a folder.
    Background(PathBuf),
    /// The empty desktop, with the folder its files are in ([`menu_for_desktop`]).
    Desktop(PathBuf),
}

/// A menu bitmap as top-down BGRA rows (premultiplied, as the shell hands them out).
///
/// When `monochrome` is true (a 1-bit check-mark bitmap such as 7-Zip's `MenuLogo.bmp`), the
/// bitmap is returned as a mask: 0-bits (foreground ink) are opaque (`alpha = 255`) and 1-bits
/// (background) are transparent (`alpha = 0`), so the menu can tint it in its text colour.
#[derive(Debug, Clone)]
pub struct ShellIcon {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub monochrome: bool,
}

#[derive(Debug, Clone)]
pub struct ShellItem {
    /// Command id for [`invoke`]; 0 for separators and submenus.
    pub id: u32,
    pub label: String,
    /// Text after a tab in the label (shortcut hint), if any.
    pub hint: Option<String>,
    /// Lowercased access key from a single `&` in the raw label (issue 659).
    pub mnemonic: Option<char>,
    /// Canonical verb ("open", "properties", "Windows.ModernShare"…), empty if the handler has none.
    pub verb: String,
    pub icon: Option<ShellIcon>,
    pub enabled: bool,
    /// Whether the row has Windows' tick (OneDrive's "Always keep on this device" when it is on), see [`has_tick`].
    pub checked: bool,
    pub separator: bool,
    pub children: Vec<ShellItem>,
    /// A submenu [`build_deferring`] left unfilled (the shell fills it when it opens, and that is slow: "Open with" took 70–210 ms):
    /// its items come from [`fill_deferred`] under this number.
    pub deferred: Option<u8>,
}

/// At most this many submenus are left for later in one menu; any more are filled at once, as before.
pub const MAX_DEFERRED: usize = 4;

struct Session {
    id: u64,
    cm: IContextMenu,
    /// Site attached to a background `IContextMenu`, cleared on drop before `cm` releases.
    site: Option<AttachedSite>,
    /// The folder a command runs in (see [`working_dir`]).
    dir: Option<PathBuf>,
    hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    /// The submenus left unfilled, in [`ShellItem::deferred`]'s order: their position in the top level and their menu.
    deferred: Vec<(u32, windows::Win32::UI::WindowsAndMessaging::HMENU)>,
    /// The file type "Open with" lists apps for (see [`open_with_ext`]).
    ext: Option<String>,
    /// The items the menu is for (none for a folder's background): "Open file location" reads a shortcut among them.
    items: Vec<PathBuf>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.site = None;
        unsafe {
            let _ = DestroyMenu(self.hmenu);
        }
    }
}

thread_local! {
    /// The live shell menus, newest last (each kept until invoked or released; the oldest goes when there are more than
    /// `MAX_SESSIONS`). More than one: a menu built ahead of a right click (rustyfiles prepares one while the pointer rests on a file)
    /// must not be thrown away by the next one built.
    static SESSIONS: std::cell::RefCell<Vec<Session>> = const { std::cell::RefCell::new(Vec::new()) };
}
const MAX_SESSIONS: usize = 4;

fn keep_session(s: Session) {
    // Drop evicted sessions after releasing SESSIONS: COM teardown (SetSite(None) / Release)
    // can pump STA messages and re-enter build/release.
    let mut evicted = Vec::new();
    SESSIONS.with(|v| {
        let mut v = v.borrow_mut();
        v.push(s);
        while v.len() > MAX_SESSIONS {
            evicted.push(v.remove(0));
        }
    });
    drop(evicted);
}

fn take_session(id: u64) -> Option<Session> {
    SESSIONS.with(|v| {
        let mut v = v.borrow_mut();
        let i = v.iter().position(|s| s.id == id)?;
        Some(v.remove(i))
    })
}
static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The folder a command of `target`'s menu runs in, as Explorer gives it: the items' folder, or the folder itself for its empty area.
/// Without it a command line that works on the current folder ("Run with PowerShell", a script reading files beside it) ran in
/// rustyfiles' own working folder (issue 290).
///
/// A single selected folder is its own: a registry verb written for folder items takes the selected folder from `%V`
/// ("Open with Code", "Open with Zed"), and the shell can expand `%V` from this directory instead of from the item. With the
/// folder above it there, those verbs opened the folder being viewed rather than the selected one (issue 4387). Files, several
/// items and a folder's empty area keep the folder that contains them.
fn working_dir(target: &ShellTarget) -> Option<PathBuf> {
    // (the metadata is read only for a one-item selection: a single file's folder, or a folder itself. When it cannot be read
    // there is no directory to name — guessing the folder above it was the wrong folder of issue 4387.)
    let one = |p: &Path| match std::fs::metadata(p) {
        Ok(meta) if meta.is_dir() => Some(p.to_path_buf()),
        Ok(_) => p.parent().map(Path::to_path_buf),
        Err(e) => {
            log::debug!("working_dir: {p:?}: {e}; no directory");
            None
        }
    };
    match target {
        ShellTarget::Items(items) => match &**items {
            [item] => one(item),
            _ => items.first().and_then(|p| p.parent()).map(Path::to_path_buf),
        },
        // (a drive root has no parent and is its own folder: metadata says so, as for any folder)
        ShellTarget::One(item) => one(item),
        ShellTarget::Background(dir) | ShellTarget::Desktop(dir) => Some(dir.clone()),
    }
}

/// The extension (".jpg") the shell's "Open with" lists apps for: the items' own, when they all have the same one.
fn open_with_ext(target: &ShellTarget) -> Option<String> {
    let ext = |p: &Path| p.extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
    match target {
        ShellTarget::Items(items) => {
            let first = ext(items.first()?)?;
            items.iter().all(|p| ext(p).as_ref() == Some(&first)).then_some(first)
        }
        ShellTarget::One(item) => ext(item),
        ShellTarget::Background(_) | ShellTarget::Desktop(_) => None,
    }
}

/// Whether a menu icon has no transparent pixel at all: what the shell's "Open with" gives for a packaged app, its logo on the
/// app's coloured plate (issue 1198).
fn is_opaque(icon: &ShellIcon) -> bool {
    !icon.monochrome && icon.bgra.chunks_exact(4).all(|p| p[3] == 255)
}

/// The package family and the logo file of an icon location as `IAssocHandler` gives it for a packaged app:
/// `@{Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.Paint/Files/Assets/PaintAppList.png}` gives
/// (`Microsoft.Paint_8wekyb3d8bbwe`, `Assets/PaintAppList.png`). `None` for a program's (`C:\...\krita.exe`).
fn package_icon_file(location: &str) -> Option<(String, String)> {
    let inner = location.strip_prefix("@{")?.strip_suffix('}')?;
    let (full_name, resource) = inner.split_once('?')?;
    // (a full name is Name_Version_Architecture_ResourceId_PublisherId, and a package name has no "_")
    let parts: Vec<&str> = full_name.split('_').collect();
    let [name, _, _, _, publisher] = parts[..] else { return None };
    let path = resource.strip_prefix("ms-resource://")?;
    let at = path.to_ascii_lowercase().find("/files/")?;
    let file = &path[at + "/files/".len()..];
    (!name.is_empty() && !publisher.is_empty() && !file.is_empty()).then(|| (format!("{name}_{publisher}"), file.to_string()))
}

/// The apps "Open with" lists for `ext`, by the name the menu shows: their icon location.
fn open_with_icon_locations(ext: &str) -> std::collections::HashMap<String, String> {
    use windows::Win32::UI::Shell::{ASSOC_FILTER_NONE, IAssocHandler, SHAssocEnumHandlers};
    let take = |p: windows::core::PWSTR| -> String {
        if p.is_null() {
            return String::new();
        }
        let s = unsafe { p.to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(p.0 as _)) };
        s
    };
    let mut out = std::collections::HashMap::new();
    let Ok(en) = (unsafe { SHAssocEnumHandlers(&windows::core::HSTRING::from(ext), ASSOC_FILTER_NONE) }) else {
        return out;
    };
    loop {
        let mut h: [Option<IAssocHandler>; 1] = [None];
        let mut n = 0u32;
        if unsafe { en.Next(&mut h, Some(&mut n)) }.is_err() || n == 0 {
            break;
        }
        let Some(h) = h[0].take() else { break };
        let name = unsafe { h.GetUIName() }.map(take).unwrap_or_default();
        let mut location = windows::core::PWSTR::null();
        let mut index = 0i32;
        if !name.is_empty() && unsafe { h.GetIconLocation(&mut location, &mut index) }.is_ok() {
            // (looked up by the menu row's label, which is shown this way: see `parse_label`)
            out.insert(readable_label(&name).to_string(), take(location));
        }
    }
    out
}

/// Gives the packaged apps of "Open with" their transparent logo in place of the one on a coloured plate the shell draws
/// (issue 1198). "Open with" is the list that holds the shell's "openas" ("Choose another app"); in it, only an icon with no
/// transparent pixel is replaced, and only by the unplated file of the app of that name: a program's icon, or a package without
/// such a file, stays as the shell gave it. The apps are asked for (some 40 ms) only when there is such an icon.
fn unplate_app_icons(items: &mut [ShellItem], ext: &str) {
    if items.iter().any(|it| it.verb.eq_ignore_ascii_case("openas")) && items.iter().any(|it| it.icon.as_ref().is_some_and(is_opaque)) {
        let locations = open_with_icon_locations(ext);
        // (the menu draws its icons 16 px big: the file for the system's scale, so that it is not blown up from 16 px)
        let px = (16 * unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96)).div_ceil(96);
        for it in items.iter_mut().filter(|it| it.icon.as_ref().is_some_and(is_opaque)) {
            let Some((family, file)) = locations.get(&it.label).and_then(|l| package_icon_file(l)) else { continue };
            // (straight alpha, as the PNG has it: what the menu's renderer blends)
            if let Some(b) = crate::dock::iconload::package_unplated_file(&family, &file, px) {
                it.icon = Some(ShellIcon { width: b.width, height: b.height, bgra: b.data, monochrome: false });
            }
        }
    }
    for it in items.iter_mut() {
        unplate_app_icons(&mut it.children, ext);
    }
}

fn context_menu_for(owner: HWND, target: &ShellTarget) -> anyhow::Result<(IContextMenu, Place, Option<AttachedSite>)> {
    Ok(match target {
        ShellTarget::Items(items) => (menu_for_items(owner, items)?, Place::Items, None),
        ShellTarget::One(item) => (menu_for_one(owner, item)?, Place::Other, None),
        ShellTarget::Background(dir) => {
            let (cm, site) = menu_for_background(owner, dir)?;
            (cm, Place::Other, site)
        }
        ShellTarget::Desktop(_) => {
            let (cm, site) = menu_for_desktop(owner)?;
            (cm, Place::Desktop, site)
        }
    })
}

/// Builds the shell menu for `target` and returns it as data plus a session id for
/// [`invoke`]. Submenus that fill themselves on demand (Send to, Open with…) are initialised
/// here. Call on the shell STA thread.
pub fn build(owner: HWND, target: &ShellTarget, extended: bool) -> anyhow::Result<(u64, Vec<ShellItem>)> {
    build_ex(owner, target, extended, false)
}

/// [`build`], leaving for later the first-level submenus the shell fills only when they open ("Open with", "Cast to device"): they
/// come back with [`ShellItem::deferred`] set and no items, and [`fill_deferred`] fills them. Call on the shell STA thread.
pub fn build_deferring(owner: HWND, target: &ShellTarget) -> anyhow::Result<(u64, Vec<ShellItem>)> {
    build_ex(owner, target, false, true)
}

/// Fills the submenus [`build_deferring`] left for later in session `session`: (their [`ShellItem::deferred`] number, their
/// items). Call on the shell STA thread, after `build_deferring`.
pub fn fill_deferred(session: u64) -> anyhow::Result<Vec<(u8, Vec<ShellItem>)>> {
    // The session's parts are copied out and SESSIONS is let go before any handler runs: a handler that pumps messages (the same
    // reason `keep_session` drops outside the borrow) can re-enter `build` and `keep_session`, and that borrow_mut panicked with
    // "already borrowed" while this one was held (issue 4630, right click on an app of shell:AppsFolder, "Show more options").
    let (cm, deferred, ext) = SESSIONS.with(|v| {
        let v = v.borrow();
        let s = v.iter().find(|s| s.id == session).ok_or_else(|| anyhow::anyhow!("menu session expired"))?;
        Ok::<_, anyhow::Error>((s.cm.clone(), s.deferred.clone(), s.ext.clone()))
    })?;
    let cm3: Option<IContextMenu3> = cm.cast().ok();
    let cm2: Option<IContextMenu2> = cm.cast().ok();
    let mut out = Vec::new();
    for (k, &(pos, sub)) in deferred.iter().enumerate() {
        unsafe {
            init_submenu(cm3.as_ref(), cm2.as_ref(), sub, pos);
            let mut children = read_menu(&cm, cm3.as_ref(), cm2.as_ref(), sub, 1, None);
            trim_separators(&mut children);
            if let Some(ext) = &ext {
                unplate_app_icons(&mut children, ext);
            }
            out.push((k as u8, children));
        }
    }
    // a submenu filled now may have loaded handlers of its own: kept loaded as well (issue 605)
    crate::extpin::pin_loaded();
    Ok(out)
}

/// Lets a submenu that fills itself when it opens (Send to, Open with…) do so.
unsafe fn init_submenu(
    cm3: Option<&IContextMenu3>,
    cm2: Option<&IContextMenu2>,
    sub: windows::Win32::UI::WindowsAndMessaging::HMENU,
    pos: u32,
) {
    let (wp, lp) = (WPARAM(sub.0 as usize), LPARAM(pos as isize));
    unsafe {
        if let Some(c3) = cm3 {
            let mut res = LRESULT(0);
            let _ = c3.HandleMenuMsg2(WM_INITMENUPOPUP, wp, lp, Some(&mut res));
        } else if let Some(c2) = cm2 {
            let _ = c2.HandleMenuMsg(WM_INITMENUPOPUP, wp, lp);
        }
    }
}

/// Verbs of the rows that are greyed out for a reason of their own (nothing to paste, read-only…), not because their state is
/// still to come: a menu with only those greyed rows is not waited for.
const PLAIN_GREY_VERBS: &[&str] = &["cut", "copy", "paste", "pastelink", "delete", "rename", "undelete", "link"];

/// Whether a greyed-out leaf row may be one whose state is still to come (see `build_ex`).
fn needs_state_wait(items: &[ShellItem]) -> bool {
    items.iter().any(|i| {
        if i.separator {
            return false;
        }
        if i.children.is_empty() && i.deferred.is_none() {
            i.id != 0 && !i.enabled && !PLAIN_GREY_VERBS.contains(&i.verb.to_ascii_lowercase().as_str())
        } else {
            needs_state_wait(&i.children)
        }
    })
}

/// Refreshes `enabled` and `checked` of `items` directly from the live `hmenu`.
///
/// WHY: polling with `read_menu` re-sent `WM_INITMENUPOPUP` to every submenu, expanded submenus that `build_deferring` left for
/// later, and queried every verb and icon again on every tick. A permanently disabled row (such as OneDrive's "Folder color")
/// repeated all of that for the entire wait.
unsafe fn refresh_states(
    hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    items: &mut [ShellItem],
    deferred: &[(u32, windows::Win32::UI::WindowsAndMessaging::HMENU)],
) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemInfoW, MENUITEMINFOW, MFS_DISABLED, MFT_SEPARATOR, MIIM_CHECKMARKS, MIIM_FTYPE,
        MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
    };
    use windows::core::PWSTR;
    let has_expanded_sub = items.iter().any(|it| !it.children.is_empty());
    let mut matched = vec![false; items.len()];
    let n = unsafe { GetMenuItemCount(Some(hmenu)) };
    for i in 0..n.max(0) {
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_CHECKMARKS,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(hmenu, i as u32, true, &mut mii) }.is_err() || mii.fType.contains(MFT_SEPARATOR) {
            continue;
        }
        if !mii.hSubMenu.is_invalid() {
            if !has_expanded_sub || deferred.iter().any(|&(_, sub)| sub == mii.hSubMenu) {
                continue;
            }
            let mut buf = [0u16; 512];
            let mut name = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: (buf.len() - 1) as u32,
                ..Default::default()
            };
            if unsafe { GetMenuItemInfoW(hmenu, i as u32, true, &mut name) }.is_err() {
                continue;
            }
            let raw = String::from_utf16_lossy(&buf[..(name.cch as usize).min(buf.len())]);
            let (label, _, _) = parse_label(&raw);
            for item in items.iter_mut().filter(|it| !it.children.is_empty() && it.label == label) {
                unsafe { refresh_states(mii.hSubMenu, &mut item.children, &[]) };
            }
        } else if (1..=0x7FFF).contains(&mii.wID) {
            let enabled = !mii.fState.contains(MFS_DISABLED);
            let checked = has_tick(&mii);
            for (idx, item) in items.iter_mut().enumerate() {
                if !matched[idx] && item.id == mii.wID {
                    item.enabled = enabled;
                    item.checked = checked;
                    matched[idx] = true;
                }
            }
        }
    }
}

/// Lets the messages of this thread run for up to `duration`, so handlers that post their work here can finish it.
fn pump_messages_for(duration: std::time::Duration) {
    use windows::Win32::Foundation::WAIT_FAILED;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
        TranslateMessage,
    };
    let end = std::time::Instant::now() + duration;
    loop {
        unsafe {
            let mut msg = MSG::default();
            while std::time::Instant::now() < end && PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let Some(left) = end.checked_duration_since(std::time::Instant::now()) else {
            break;
        };
        let wait_ms = left.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128) as u32;
        if wait_ms == 0 {
            break;
        }
        if unsafe { MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE) } == WAIT_FAILED {
            break;
        }
    }
}

fn trim_separators(items: &mut Vec<ShellItem>) {
    while items.first().is_some_and(|c| c.separator) {
        items.remove(0);
    }
    while items.last().is_some_and(|c| c.separator) {
        items.pop();
    }
}

/// What a menu is opened on, as far as its flags go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    /// Items of a file list, which can be renamed there.
    Items,
    /// A single item without a rename box (the sidebar), or a folder's empty area.
    Other,
    /// The empty desktop.
    Desktop,
}

/// Flags for `IContextMenu::QueryContextMenu`.
///
/// `CMF_ASYNCVERBSTATE` is only passed on Windows 11: Explorer asks for it so Windows omits commands registered for Windows 11's
/// new menu (e.g. Bandizip's "Bandizip >" over its own classic rows). On Windows 10 there is no new menu, so omitting the flag
/// lets `DefContextMenu` compute `IExplorerCommand` states synchronously without putting items in greyed out first.
///
/// `CMF_EXPLORE` says the menu is for a window that shows folders. The desktop is not one, and Explorer's own desktop menu is asked
/// without it: with it NVIDIA App leaves its row out (issue 6696, measured with every other flag the same).
fn query_flags(place: Place, extended: bool, is_win11: bool) -> u32 {
    let mut flags = CMF_NORMAL;
    if place != Place::Desktop {
        flags |= CMF_EXPLORE;
    }
    if is_win11 {
        flags |= CMF_ASYNCVERBSTATE;
    }
    if place == Place::Items {
        flags |= CMF_CANRENAME;
    }
    if extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    flags
}

fn build_ex(owner: HWND, target: &ShellTarget, extended: bool, defer: bool) -> anyhow::Result<(u64, Vec<ShellItem>)> {
    let _watch = crate::menuskip::watch(target);
    let (cm, place, site) = context_menu_for(owner, target)?;
    unsafe {
        let hmenu = CreatePopupMenu()?;
        let is_win11 = crate::osver::is_win11();
        let flags = query_flags(place, extended, is_win11);
        if let Err(e) = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, flags).ok() {
            let _ = DestroyMenu(hmenu);
            return Err(e.into());
        }
        let cm3: Option<IContextMenu3> = cm.cast().ok();
        let cm2: Option<IContextMenu2> = cm.cast().ok();
        // The menu itself is "opened" before it is read, as Windows does for Explorer's (TrackPopupMenu sends WM_INITMENUPOPUP for
        // the top menu too): asked for with CMF_ASYNCVERBSTATE, a command whose state comes later (Notepad++'s "Edit with
        // Notepad++", New+, WPS) is put in greyed out and only takes its real state then. Only the submenus got the message, so on
        // some PCs those rows stayed grey in rustyfiles while File Explorer's menu had them working (issues 1713, 1793).
        init_submenu(cm3.as_ref(), cm2.as_ref(), hmenu, 0);
        let mut deferred = Vec::new();
        let mut items = read_menu(&cm, cm3.as_ref(), cm2.as_ref(), hmenu, 0, defer.then_some(&mut deferred));
        // A command asked for with CMF_ASYNCVERBSTATE is put in greyed out and gets its real state a moment later, from the
        // handler's own thread, on the live menu: File Explorer shows the menu long enough to see it, a menu read once does not.
        // Notepad++'s "Edit with Notepad++" stayed grey this way on some PCs (issues 1713, 1793, 2599). Poll in short steps and
        // return as soon as all greyed-out async items have updated.
        if is_win11 && !items.is_empty() && needs_state_wait(&items) {
            const STEP: std::time::Duration = std::time::Duration::from_millis(25);
            // (a row that never leaves grey holds the whole menu back this long)
            const MAX_WAIT: std::time::Duration = std::time::Duration::from_millis(300);
            let deadline = std::time::Instant::now() + MAX_WAIT;
            while needs_state_wait(&items) {
                let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    break;
                };
                if left < std::time::Duration::from_millis(1) {
                    refresh_states(hmenu, &mut items, &deferred);
                    break;
                }
                pump_messages_for(left.min(STEP));
                refresh_states(hmenu, &mut items, &deferred);
            }
        }
        let ext = open_with_ext(target);
        if let Some(ext) = &ext {
            unplate_app_icons(&mut items, ext);
        }
        // the handlers are loaded now: keep them loaded (a handler unloaded under its own objects ends the process, issue 605)
        crate::extpin::pin_loaded();
        let id = NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        keep_session(Session { id, cm, site, dir: working_dir(target), hmenu, deferred, ext, items: target_items(target) });
        Ok((id, items))
    }
}

/// Runs command `id` of session `session` (from [`build`]). `screen` is where the menu was
/// opened (some handlers place their UI there). Call on the shell STA thread.
pub fn invoke(owner: HWND, session: u64, id: u32, screen: (i32, i32)) -> anyhow::Result<MenuOutcome> {
    let Some(s) = take_session(session) else {
        anyhow::bail!("menu session expired");
    };
    // (a row of New in the app's own menu, "Word document": the caller opens the new file's rename box, as for a text file, issue 7966)
    let r = invoke_offset(owner, &s.cm, s.dir.as_deref(), &s.items, id - 1, screen, false, true);
    drop(s);
    crate::extpin::pin_loaded();
    r
}

/// Drops the live session `session` (menu closed without choosing a shell command).
pub fn release(session: u64) {
    drop(take_session(session));
}

/// Whether a verb starts something Windows asks permission for (UAC): "Run as administrator" and the installers' own rows. Pure.
fn asks_permission(verb: &str) -> bool {
    ["runas", "runasuser", "install", "repair", "uninstall"].iter().any(|v| v.eq_ignore_ascii_case(verb.trim()))
}

/// The window a command is run in the name of. `owner` is the shell thread's hidden window, and a permission question asked for a
/// window that is not in front opens minimized (see `shell::asking_window`; Discord, 1.3.5-beta.3: "Run as administrator" from a
/// folder), so those commands name the window in front.
fn asker(owner: HWND, verb: &str) -> HWND {
    let front = if asks_permission(verb) { crate::shell::asking_window() } else { HWND::default() };
    if front.is_invalid() { owner } else { front }
}

/// Invokes a canonical verb ("properties", "Windows.ModernShare", "openas"…) on `target`
/// without showing a menu. Call on the shell STA thread.
pub fn invoke_verb(owner: HWND, target: &ShellTarget, verb: &str, screen: (i32, i32)) -> anyhow::Result<()> {
    let (cm, _, _site) = context_menu_for(owner, target)?;
    unsafe {
        // handlers only answer verbs after QueryContextMenu
        let hmenu = CreatePopupMenu()?;
        let _ = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE);
        let verb_a = std::ffi::CString::new(verb).unwrap_or_default();
        let verb_w = wide(verb);
        let dir = working_dir(target);
        let dir_a = dir.as_ref().filter(|d| d.to_string_lossy().is_ascii()).and_then(|d| std::ffi::CString::new(d.to_string_lossy().as_bytes()).ok());
        let dir_w = dir.as_ref().map(|d| wide(d));
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
            hwnd: asker(owner, verb),
            lpDirectory: dir_a.as_ref().map_or(PCSTR::null(), |d| PCSTR(d.as_ptr() as *const u8)),
            lpDirectoryW: dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            lpVerb: PCSTR(verb_a.as_ptr() as *const u8),
            lpVerbW: PCWSTR(verb_w.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ptInvoke: POINT { x: screen.0, y: screen.1 },
            ..Default::default()
        };
        let r = cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO);
        let _ = DestroyMenu(hmenu);
        crate::extpin::pin_loaded();
        r.map_err(Into::into)
    }
}

/// Runs the default command of `target`'s shell menu (what a double click on it does), for all its items at once: File Explorer
/// hands a selection to the program this way, and a player that keeps one copy running gets every file of it (issue 1363). Call on
/// the shell STA thread.
pub fn invoke_default(owner: HWND, target: &ShellTarget) -> anyhow::Result<()> {
    let (cm, _, _site) = context_menu_for(owner, target)?;
    let dir = working_dir(target);
    invoke_default_on(owner, &cm, dir.as_deref())
}

/// Runs the default command of one item with the list order as its folder view site. Issue 2098: the shell verb asks the site for the folder view and a packaged app builds its neighbouring files query from the sort columns it finds there. Call on the shell STA thread.
pub fn invoke_default_sorted(owner: HWND, item: &Path, property: &str, ascending: bool) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
    let parent = item.parent().ok_or_else(|| anyhow::anyhow!("the file has no folder"))?;
    let folder_pidl = parse(parent)?;
    let folder_item: IShellItem = unsafe { SHCreateItemFromIDList(folder_pidl.0)? };
    let item_pidl = parse(item)?;
    let selection_item: IShellItem = unsafe { SHCreateItemFromIDList(item_pidl.0)? };
    let name = wide(property);
    let mut propkey = PROPERTYKEY::default();
    unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut propkey)? };
    let cm = menu_for_one(owner, item)?;
    let ows: IObjectWithSite = cm.cast()?;
    let site: IServiceProvider = BackgroundSite { folder: folder(parent)?, folder_item, selection_item, sort: Some((propkey, ascending)) }.into();
    unsafe { ows.SetSite(&site)? };
    let _attached = AttachedSite(ows);
    invoke_default_on(owner, &cm, Some(parent))
}

fn invoke_default_on(owner: HWND, cm: &IContextMenu, dir: Option<&Path>) -> anyhow::Result<()> {
    use windows::Win32::UI::Shell::CMF_DEFAULTONLY;
    use windows::Win32::UI::WindowsAndMessaging::{GMDI_GOINTOPOPUPS, GetMenuDefaultItem};
    unsafe {
        let hmenu = CreatePopupMenu()?;
        let _ = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_DEFAULTONLY);
        let id = GetMenuDefaultItem(hmenu, 0, GMDI_GOINTOPOPUPS);
        let r = if id == u32::MAX || id == 0 {
            Err(anyhow::anyhow!("the shell menu has no default command"))
        } else {
            invoke_offset(owner, cm, dir, &[], id - 1, (0, 0), false, false).map(|_| ())
        };
        let _ = DestroyMenu(hmenu);
        crate::extpin::pin_loaded();
        r
    }
}

/// Windows Terminal's "Open in Terminal" in the classic menu: its stable and Preview builds' command classes.
pub fn is_windows_terminal_verb(verb: &str) -> bool {
    const WT: [&str; 2] = ["{9f156763-7844-4dc4-b2b1-901f640f5155}", "{02db545a-3e20-46de-83a5-1329b1e88b6b}"];
    WT.iter().any(|v| v.eq_ignore_ascii_case(verb.trim()))
}

/// Takes the shell's top-level rows whose verb `hide` names out of `hmenu` (the shell's ids are 1..=0x7FFF, offset id - 1).
fn remove_verbs(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU, cm: &IContextMenu, hide: fn(&str) -> bool) {
    use windows::Win32::UI::WindowsAndMessaging::{DeleteMenu, GetMenuItemCount, GetMenuItemID, MF_BYPOSITION};
    unsafe {
        let n = GetMenuItemCount(Some(hmenu));
        for pos in (0..n.max(0)).rev() {
            let id = GetMenuItemID(hmenu, pos);
            if (1..=0x7FFF).contains(&id) && hide(&verb_of(cm, (id - 1) as usize)) {
                let _ = DeleteMenu(hmenu, pos as u32, MF_BYPOSITION);
            }
        }
    }
}

fn verb_of(cm: &IContextMenu, offset: usize) -> String {
    let mut buf = [0u16; 256];
    unsafe {
        cm.GetCommandString(offset, GCS_VERBW, None, PSTR(buf.as_mut_ptr() as *mut u8), buf.len() as u32)
            .ok()
            .map(|_| crate::wide::from_wide(&buf))
            .unwrap_or_default()
    }
}

/// The items a menu target is for (none for a background).
fn target_items(target: &ShellTarget) -> Vec<PathBuf> {
    match target {
        ShellTarget::Items(v) => v.to_vec(),
        ShellTarget::One(p) => vec![p.clone()],
        ShellTarget::Background(_) | ShellTarget::Desktop(_) => Vec::new(),
    }
}

/// Where "Open file location" goes for the file at `path`: a shortcut's target when it is a file or folder that exists (that is what
/// Windows' own command shows), and `path` itself otherwise. Reads the .lnk, so it is COM: call it on the shell thread.
pub fn open_location(path: &Path) -> PathBuf {
    if !is_shortcut(path) {
        return path.to_path_buf();
    }
    match crate::shortcut::resolve(path) {
        Ok(info) if !info.target.as_os_str().is_empty() && info.target.exists() => info.target,
        _ => path.to_path_buf(),
    }
}

/// Where "Open file location" goes for `items`: the target of a single shortcut, when it is a file or folder that exists. Anything
/// else (several items, a shortcut to a Control Panel item, a target that is gone) is left to Windows' own command.
fn shortcut_location(items: &[PathBuf]) -> Option<PathBuf> {
    let [one] = items else { return None };
    let target = open_location(one);
    (target != *one).then_some(target)
}

fn is_shortcut(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
}

/// Whether the shell's own "New > Folder" is the app's to carry out: a folder's menu (no items) that the app added its own rows to.
fn new_folder_is_ours(verb: &str, items: &[PathBuf], own_rows: bool) -> bool {
    own_rows && items.is_empty() && verb.eq_ignore_ascii_case("NewFolder")
}

/// The extension of the file a command makes when it is an item of the shell's New menu that makes a file, chosen in a folder's menu
/// whose caller wants to know the new file (`tell`): the app's own menu, or Windows' with the app's rows added to it. Windows gives those items the extension as their verb (".txt",
/// ".docx"; the folder and the shortcut wizard are "NewFolder" and "NewLink"; measured on Windows 11 26300).
fn new_file_ext<'a>(verb: &'a str, items: &[PathBuf], tell: bool) -> Option<&'a str> {
    let ext = verb.strip_prefix('.')?;
    (tell && items.is_empty() && !ext.is_empty() && !ext.contains(['.', '/', '\\'])).then_some(ext)
}

/// The names of the files in `dir` that end in `.ext`, in any letter case (none when the folder cannot be read).
fn names_with_ext(dir: &Path, ext: &str) -> std::collections::HashSet<std::ffi::OsString> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    rd.flatten()
        .map(|e| e.file_name())
        .filter(|n| Path::new(n).extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
        .collect()
}

/// The file a New item made: the one name `after` has that `before` did not. None when there is none, or more than one (another
/// program wrote into the folder meanwhile): no rename box then, rather than one on the wrong file.
fn made_file(before: &std::collections::HashSet<std::ffi::OsString>, after: std::collections::HashSet<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    let mut new = after.into_iter().filter(|n| !before.contains(n));
    let one = new.next()?;
    new.next().is_none().then_some(one)
}

/// The one picture that Windows' "Set as desktop background" was chosen for. Several pictures make a slide show, which stays Windows'.
fn wallpaper_is_ours<'a>(verb: &str, items: &'a [PathBuf]) -> Option<&'a Path> {
    match items {
        [one] if verb.eq_ignore_ascii_case("setdesktopwallpaper") => Some(one),
        _ => None,
    }
}

fn invoke_offset(owner: HWND, cm: &IContextMenu, dir: Option<&Path>, items: &[PathBuf], offset: u32, (x, y): (i32, i32), own_rows: bool, tell_new_file: bool) -> anyhow::Result<MenuOutcome> {
    let verb = verb_of(cm, offset as usize);
    if verb.eq_ignore_ascii_case("rename") {
        return Ok(MenuOutcome::Rename);
    }
    if dir.is_some() && new_folder_is_ours(&verb, items, own_rows) {
        return Ok(MenuOutcome::NewFolder);
    }
    // ("opencontaining" is the verb Windows gives a shortcut's "Open file location", measured on Windows 11 26300)
    if verb.eq_ignore_ascii_case("opencontaining")
        && let Some(target) = shortcut_location(items)
    {
        return Ok(MenuOutcome::OpenLocation(target));
    }
    // Windows' "Set as desktop background" asks Explorer's desktop to take the picture: with rustyfiles as the shell nobody does, and
    // the old picture stayed (Discord, 1.3.5-beta.2). Ours is set directly.
    if let Some(picture) = wallpaper_is_ours(&verb, items)
        && !crate::desktop::showdesktop::explorer_running()
    {
        crate::fileactions::set_wallpaper(picture)?;
        return Ok(MenuOutcome::Invoked(verb));
    }
    // (the ANSI copy only for an ASCII path: other text would reach an ANSI handler as UTF-8 bytes; Unicode handlers read the W one)
    let dir_a = dir.filter(|d| d.to_string_lossy().is_ascii()).and_then(|d| std::ffi::CString::new(d.to_string_lossy().as_bytes()).ok());
    let dir_w = dir.map(|d| wide(d));
    let info = CMINVOKECOMMANDINFOEX {
        lpDirectory: dir_a.as_ref().map_or(PCSTR::null(), |d| PCSTR(d.as_ptr() as *const u8)),
        lpDirectoryW: dir_w.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: asker(owner, &verb),
        lpVerb: PCSTR(offset as usize as *const u8),
        lpVerbW: PCWSTR(offset as usize as *const u16),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: POINT { x, y },
        ..Default::default()
    };
    // A New item that makes a file: the names before the command, to find the file it makes. Windows makes it before InvokeCommand
    // returns (measured), and names it in the user's language ("New Text Document.txt", "... (2).txt"), so it is found, not guessed.
    let new_file = dir.zip(new_file_ext(&verb, items, tell_new_file)).map(|(d, ext)| (d, ext.to_owned(), names_with_ext(d, ext)));
    unsafe { cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO) }?;
    if let Some((d, ext, before)) = new_file
        && let Some(name) = made_file(&before, names_with_ext(d, &ext))
    {
        return Ok(MenuOutcome::NewFile(d.join(name)));
    }
    Ok(MenuOutcome::Invoked(verb))
}

/// Parses a Win32 menu item label such as `"&Open\tCtrl+O"` or `"반디집(&G)"` into
/// `(cleaned_label, shortcut_hint, access_key)`. `"&&"` stays a literal ampersand.
pub fn parse_label(raw: &str) -> (String, Option<String>, Option<char>) {
    let (text, hint) = match raw.split_once('\t') {
        Some((t, h)) => (t, Some(h.trim().to_string()).filter(|h| !h.is_empty())),
        None => (raw, None),
    };
    let mut out = String::with_capacity(text.len());
    let mut mnemonic = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            } else if mnemonic.is_none()
                && let Some(&next) = chars.peek()
                && (next.is_alphanumeric() || next.is_ascii_punctuation())
            {
                mnemonic = next.to_lowercase().next();
            }
            continue;
        }
        out.push(c);
    }
    (readable_label(out.trim()).to_string(), hint, mnemonic)
}

/// A name as the menu shows it: without the U+FFFD and spaces around a readable name (issue 5498: a verb registered under a
/// name that lost its text, "�� EmEditor ��"). Damage inside the name, a name with no letter or digit left and a name without
/// damage at its ends stay as they are. Display only: verbs and ids are untouched.
pub fn readable_label(label: &str) -> &str {
    let around = |c: char| c == '\u{FFFD}' || c.is_whitespace();
    let inner = label.trim_matches(around);
    // (U+FFFD in the whole and none in what is left: it was only at the ends)
    let damaged_end = label.contains('\u{FFFD}') && !inner.contains('\u{FFFD}');
    if damaged_end && inner.chars().any(char::is_alphanumeric) { inner } else { label }
}

/// "&Open\tCtrl+O" → ("Open", Some("Ctrl+O")); "&&" stays a literal ampersand.
pub fn clean_label(raw: &str) -> (String, Option<String>) {
    let (label, hint, _) = parse_label(raw);
    (label, hint)
}

unsafe fn read_menu(
    cm: &IContextMenu,
    cm3: Option<&IContextMenu3>,
    cm2: Option<&IContextMenu2>,
    hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    depth: u32,
    // (the top level only) where to leave for later the submenus the shell fills when they open: see `build_deferring`
    mut defer: Option<&mut Vec<(u32, windows::Win32::UI::WindowsAndMessaging::HMENU)>>,
) -> Vec<ShellItem> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemInfoW, MENUITEMINFOW, MFS_DISABLED, MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_BITMAP,
        MIIM_CHECKMARKS, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
    };
    use windows::core::PWSTR;
    let mut out = Vec::new();
    let n = unsafe { GetMenuItemCount(Some(hmenu)) };
    for i in 0..n.max(0) {
        let mut buf = [0u16; 512];
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_BITMAP | MIIM_CHECKMARKS,
            dwTypeData: PWSTR(buf.as_mut_ptr()),
            cch: (buf.len() - 1) as u32,
            ..Default::default()
        };
        if unsafe { GetMenuItemInfoW(hmenu, i as u32, true, &mut mii) }.is_err() {
            continue;
        }
        if mii.fType.contains(MFT_SEPARATOR) {
            out.push(ShellItem {
                id: 0,
                label: String::new(),
                hint: None,
                mnemonic: None,
                verb: String::new(),
                icon: None,
                enabled: false,
                checked: false,
                separator: true,
                children: Vec::new(),
                deferred: None,
            });
            continue;
        }
        let raw = String::from_utf16_lossy(&buf[..(mii.cch as usize).min(buf.len())]);
        let (label, hint, mnemonic) = parse_label(&raw);
        if label.is_empty() || mii.fType.contains(MFT_OWNERDRAW) && label.is_empty() {
            continue;
        }
        let mut children = Vec::new();
        if !mii.hSubMenu.is_invalid() {
            if depth >= 3 {
                continue;
            }
            // A submenu the shell fills only when it opens holds, until then, one item that repeats its own name ("Open with",
            // "Cast to device"). Filling it is what is slow: left for later (`fill_deferred`).
            if let Some(list) = defer.as_deref_mut()
                && list.len() < MAX_DEFERRED
                && unsafe { is_placeholder_submenu(mii.hSubMenu, &raw) }
            {
                let k = list.len() as u8;
                list.push((i as u32, mii.hSubMenu));
                let verb = if (1..=0x7FFF).contains(&mii.wID) { verb_of(cm, (mii.wID - 1) as usize) } else { String::new() };
                out.push(ShellItem {
                    id: 0,
                    label,
                    hint,
                    mnemonic,
                    verb,
                    icon: unsafe { item_icon(&mii) },
                    enabled: !mii.fState.contains(MFS_DISABLED),
                    checked: has_tick(&mii),
                    separator: false,
                    children: Vec::new(),
                    deferred: Some(k),
                });
                continue;
            }
            // let lazily filled submenus (Send to, Open with…) populate themselves
            unsafe { init_submenu(cm3, cm2, mii.hSubMenu, i as u32) };
            children = unsafe { read_menu(cm, cm3, cm2, mii.hSubMenu, depth + 1, None) };
            // trim separators at the ends / empty submenus
            trim_separators(&mut children);
            if children.is_empty() {
                continue;
            }
        }
        let id = if mii.hSubMenu.is_invalid() && (1..=0x7FFF).contains(&mii.wID) { mii.wID } else { 0 };
        if id == 0 && children.is_empty() {
            continue;
        }
        let verb = if id > 0 { verb_of(cm, (id - 1) as usize) } else { String::new() };
        out.push(ShellItem {
            id,
            label,
            hint,
            mnemonic,
            verb,
            icon: unsafe { item_icon(&mii) },
            enabled: !mii.fState.contains(MFS_DISABLED),
            checked: has_tick(&mii),
            separator: false,
            children,
            deferred: None,
        });
    }
    out
}

/// Whether `sub`, not yet opened, holds only the one item the shell puts in a submenu it fills when it opens: an item with the
/// submenu's own name (`parent_raw`, the parent item's text as the menu has it).
unsafe fn is_placeholder_submenu(sub: windows::Win32::UI::WindowsAndMessaging::HMENU, parent_raw: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemInfoW, MENUITEMINFOW, MIIM_STRING};
    unsafe {
        if GetMenuItemCount(Some(sub)) != 1 {
            return false;
        }
        let mut buf = [0u16; 512];
        let mut mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STRING,
            dwTypeData: windows::core::PWSTR(buf.as_mut_ptr()),
            cch: (buf.len() - 1) as u32,
            ..Default::default()
        };
        if GetMenuItemInfoW(sub, 0, true, &mut mii).is_err() {
            return false;
        }
        let text = String::from_utf16_lossy(&buf[..(mii.cch as usize).min(buf.len())]);
        !text.is_empty() && text == parent_raw
    }
}

/// An item's picture: its item bitmap, or else the check-mark bitmap that some handlers
/// (7-Zip, issue 397) set as their icon, which Explorer shows the same way. Standard Windows
/// check marks leave `hbmpChecked` and `hbmpUnchecked` null; a real bitmap placed there —
/// including 7-Zip's 1-bit `MenuLogo.bmp` — is an icon supplied by the handler.
unsafe fn item_icon(mii: &windows::Win32::UI::WindowsAndMessaging::MENUITEMINFOW) -> Option<ShellIcon> {
    use windows::Win32::UI::WindowsAndMessaging::MFS_CHECKED;
    let mark = if mii.fState.contains(MFS_CHECKED) { mii.hbmpChecked } else { mii.hbmpUnchecked };
    unsafe { bitmap_bgra(mii.hbmpItem).or_else(|| bitmap_bgra(mark)) }
}

/// Whether Windows draws its own tick on the item. A checked item with a picture of its own in `hbmpChecked` shows that picture
/// instead, which [`item_icon`] reads.
fn has_tick(mii: &windows::Win32::UI::WindowsAndMessaging::MENUITEMINFOW) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::MFS_CHECKED;
    mii.fState.contains(MFS_CHECKED) && mii.hbmpChecked.is_invalid()
}

/// Reads a menu item bitmap as BGRA. Special `HBMMENU_*` values (owner-drawn callbacks,
/// system glyphs) yield `None`.
unsafe fn bitmap_bgra(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<ShellIcon> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW, HGDIOBJ, ReleaseDC,
    };
    let raw = hbm.0 as isize;
    if (-1..=11).contains(&raw) {
        return None;
    }
    let mut bm = BITMAP::default();
    if unsafe { GetObjectW(HGDIOBJ(hbm.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) } == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if bm.bmBitsPixel == 0 || w <= 0 || h <= 0 || w > 256 || h > 256 {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let hdc = unsafe { GetDC(None) };
    let lines = unsafe { GetDIBits(hdc, hbm, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS) };
    unsafe {
        ReleaseDC(None, hdc);
    }
    if lines == 0 {
        return None;
    }
    let monochrome = bm.bmBitsPixel == 1;
    if monochrome {
        // Windows draws 1-bit check-mark bitmaps (7-Zip's MenuLogo.bmp) using the menu's own
        // colours: 0-bits (black) in the text colour and 1-bits (white) as the background.
        // Return a mask with transparent white pixels and opaque black pixels so both light and
        // dark menus can tint it cleanly in their text colour (issue 397).
        for p in buf.chunks_exact_mut(4) {
            if p[0] > 127 {
                p.copy_from_slice(&[0, 0, 0, 0]);
            } else {
                p.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    } else if bm.bmBitsPixel < 32 || buf.chunks_exact(4).all(|p| p[3] == 0) {
        // bitmaps without an alpha channel come back with alpha 0 everywhere
        for p in buf.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    Some(ShellIcon { width: w as u32, height: h as u32, bgra: buf, monochrome })
}

/// Told `true` before one of Windows' menus takes the front from the app's window and `false` when it is gone: the app's window keeps
/// its active look meanwhile, as Explorer's does under its menus.
static ACTIVE_LOOK: std::sync::OnceLock<fn(bool)> = std::sync::OnceLock::new();

/// Sets what is told when one of Windows' menus opens and closes (see [`ACTIVE_LOOK`]). Once, at start.
pub fn on_active_look(tell: fn(bool)) {
    let _ = ACTIVE_LOOK.set(tell);
}

/// Takes the mouse buttons for up on this thread. The right click that asked for the menu belongs to the app's window: this thread took
/// over the state with the button down and never hears of its release, and a menu that takes a button for down passes over every
/// key, Escape too.
fn forget_buttons() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState, VK_LBUTTON, VK_RBUTTON};
    let mut keys = [0u8; 256];
    unsafe {
        if GetKeyboardState(&mut keys).is_ok() {
            keys[VK_LBUTTON.0 as usize] &= 0x7f;
            keys[VK_RBUTTON.0 as usize] &= 0x7f;
            let _ = SetKeyboardState(&keys);
        }
    }
}

/// Shows `hmenu` and waits for the choice. `owner`, the thread's hidden window, has to be in front for that. The app's window that was
/// in front looks active under the menu and is in front again after it (issue 3609: its Mica or Acrylic went flat under the menu and
/// stayed flat after it, and the keyboard stayed with the hidden window until the next click).
unsafe fn track(owner: HWND, hmenu: HMENU, (x, y): (i32, i32)) -> BOOL {
    unsafe {
        let front = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(front, Some(&mut process));
        let ours = front != owner && process == std::process::id();
        let tell = ACTIVE_LOOK.get().filter(|_| ours);
        if let Some(tell) = tell {
            tell(true);
        }
        let _ = SetForegroundWindow(owner);
        crate::menu_theme::apply();
        forget_buttons();
        let cmd = TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, owner, None);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        if let Some(tell) = tell {
            tell(false);
        }
        if ours && IsWindowVisible(front).as_bool() {
            // (none is in front for a moment while a click that closed the menu brings its window there)
            let mut now = GetForegroundWindow();
            for _ in 0..20 {
                if !now.is_invalid() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                now = GetForegroundWindow();
            }
            if now == owner {
                let _ = SetForegroundWindow(front);
            } else if now != front {
                // (a click on another program closed the menu: the window was told to look active and is not. Sent, not posted: a
                // posted message would come after the window's own activation, when that follows)
                let _ = SendNotifyMessageW(front, WM_NCACTIVATE, WPARAM(0), LPARAM(0));
            }
        }
        cmd
    }
}

fn run_menu(
    owner: HWND,
    cm: &IContextMenu,
    watch: crate::menuskip::Watch,
    dir: Option<&Path>,
    items: &[PathBuf],
    (x, y): (i32, i32),
    extended: bool,
    place: Place,
    extra: &[ExtraItem],
    subs: &[ExtraSub],
    hidden: Option<&HiddenLabelFilter>,
) -> anyhow::Result<MenuOutcome> {
    unsafe {
        let hmenu = CreatePopupMenu()?;
        let flags = query_flags(place, extended, crate::osver::is_win11());
        if let Err(e) = cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, flags).ok() {
            let _ = DestroyMenu(hmenu);
            return Err(e.into());
        }
        // (Windows has answered: from here the menu waits for the user)
        drop(watch);
        // (among our own rows on the desktop already)
        if place == Place::Desktop {
            remove_verbs(hmenu, cm, |v| v.eq_ignore_ascii_case("display") || v.eq_ignore_ascii_case("personalize"));
        }
        // Unlike the Fluent menu, the native IContextMenu rows are still raw HMENU entries here.
        // Apply the same user-hidden labels before adding our own rows. We do not alter any command
        // IDs, so the shell still receives the offset it assigned in QueryContextMenu.
        if let Some(hide) = hidden {
            remove_hidden_labels(hmenu, hide);
        }
        let has_new = items.is_empty() && place == Place::Other && !extra.is_empty() && has_new_submenu(hmenu, |offset| verb_of(cm, offset));
        insert_extras(hmenu, extra, has_new);
        insert_subs(hmenu, subs);
        // inalterm chosen as rustyfiles' terminal: Windows Terminal's own "Open in Terminal" goes, our row (named inalterm) stays
        // (user, 2026-12-23: "the old context menu should not show Terminal when inalterm is the default, inalterm instead")
        if crate::shell::is_inalterm_selected() {
            remove_verbs(hmenu, cm, is_windows_terminal_verb);
        }
        crate::extpin::pin_loaded();

        let cm2: Option<IContextMenu2> = cm.cast().ok();
        let cm3: Option<IContextMenu3> = cm.cast().ok();
        MENU_HOOK.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |msg: u32, wp: WPARAM, lp: LPARAM| -> Option<LRESULT> {
                match msg {
                    WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                        if let Some(c3) = &cm3 {
                            let mut res = LRESULT(0);
                            if c3.HandleMenuMsg2(msg, wp, lp, Some(&mut res)).is_ok() {
                                return Some(res);
                            }
                        } else if let Some(c2) = &cm2 {
                            if c2.HandleMenuMsg(msg, wp, lp).is_ok() {
                                return Some(LRESULT(0));
                            }
                        }
                        None
                    }
                    _ => None,
                }
            }));
        });

        let cmd = track(owner, hmenu, (x, y));
        MENU_HOOK.with(|h| *h.borrow_mut() = None);

        let id = cmd.0 as u32;
        let result = if id == 0 {
            Ok(MenuOutcome::Dismissed)
        } else if id >= EXTRA_BASE {
            Ok(MenuOutcome::Custom(id - EXTRA_BASE))
        } else {
            invoke_offset(owner, cm, dir, items, id - 1, (x, y), !extra.is_empty(), !extra.is_empty())
        };
        let _ = DestroyMenu(hmenu);
        // (submenus filled while it was open and the command itself may have loaded more)
        crate::extpin::pin_loaded();
        result
    }
}

/// A menu row's words as people read them: no `&` accelerator mark, no `\t` shortcut, any letter case.
pub fn plain_label(s: &str) -> String {
    s.split('\t').next().unwrap_or("").replace('&', "").trim().to_lowercase()
}

/// The entries of `extra` that Windows' menu does not already have under the same words (`existing`, as [`plain_label`] gives
/// them). Issue 446: with Windows Terminal installed, its own "Open in Terminal" stood above ours, "Open in terminal".
pub fn extras_not_in(extra: &[ExtraItem], existing: &[String]) -> Vec<ExtraItem> {
    extra.iter().filter(|it| !existing.contains(&plain_label(&it.label))).cloned().collect()
}

/// Windows fills New only when it opens. Its verb is already available, whatever the menu language (issue 7936).
fn has_new_submenu(hmenu: HMENU, verb: impl Fn(usize) -> String) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemInfoW, MENUITEMINFOW, MFS_DISABLED, MIIM_ID, MIIM_STATE, MIIM_SUBMENU};
    // SAFETY: the live menu belongs to this thread. Only the id, state and submenu handle are requested.
    let n = unsafe { GetMenuItemCount(Some(hmenu)) };
    (0..n).any(|i| {
        let mut row = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_ID | MIIM_STATE | MIIM_SUBMENU,
            ..Default::default()
        };
        unsafe { GetMenuItemInfoW(hmenu, i as u32, true, &mut row) }.is_ok()
            && !row.hSubMenu.is_invalid()
            && !row.fState.contains(MFS_DISABLED)
            && (1..=0x7FFF).contains(&row.wID)
            && verb((row.wID - 1) as usize).eq_ignore_ascii_case("New")
    })
}

/// Remove only matching, readable top-level shell rows. Unnamed/owner-drawn rows and submenus
/// without a readable caption stay intact rather than guessing what a handler meant.
/// The hidden-command list is likewise populated from top-level rows in the Fluent menu.
fn remove_hidden_labels(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU, hide: &HiddenLabelFilter) {
    use windows::Win32::UI::WindowsAndMessaging::{DeleteMenu, GetMenuItemCount, GetMenuStringW, MF_BYPOSITION};
    let mut changed = false;
    // SAFETY: the live menu belongs to this shell STA thread; reverse iteration keeps the other row
    // positions stable. The returned command IDs and the surviving submenus are never rewritten.
    unsafe {
        let n = GetMenuItemCount(Some(hmenu)).max(0);
        for pos in (0..n).rev() {
            let mut buf = [0u16; 1024];
            let len = GetMenuStringW(hmenu, pos as u32, Some(&mut buf), MF_BYPOSITION).max(0) as usize;
            // Do not match a truncated label or an empty separator/owner-drawn item.
            if len == 0 || len >= buf.len() - 1 {
                continue;
            }
            if hide(&String::from_utf16_lossy(&buf[..len])) {
                changed |= DeleteMenu(hmenu, pos as u32, MF_BYPOSITION).is_ok();
            }
        }
        if changed {
            // Removing a whole command group must not leave doubled or dangling separators.
            let seps = separators_of(hmenu);
            let first = seps.iter().position(|s| !s);
            let last = seps.iter().rposition(|s| !s);
            for (i, &sep) in seps.iter().enumerate().rev() {
                if sep && (first.is_none_or(|f| i < f) || last.is_none_or(|l| i > l) || (i > 0 && seps[i - 1])) {
                    let _ = DeleteMenu(hmenu, i as u32, MF_BYPOSITION);
                }
            }
        }
    }
}

/// The words of every row of a menu, as [`plain_label`] gives them.
fn labels_of(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU) -> Vec<String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuStringW, MF_BYPOSITION};
    let n = unsafe { GetMenuItemCount(Some(hmenu)) }.max(0);
    (0..n)
        .map(|i| {
            let mut buf = [0u16; 260];
            // SAFETY: a live menu of this thread, asked for one row's text into a buffer of the size given
            let len = unsafe { GetMenuStringW(hmenu, i as u32, Some(&mut buf), MF_BYPOSITION) }.max(0) as usize;
            plain_label(&String::from_utf16_lossy(&buf[..len.min(buf.len())]))
        })
        .collect()
}

/// Puts our own entries into Windows' menu (see [`extras_place`] for where), less those it already has (see [`extras_not_in`]).
fn insert_extras(hmenu: HMENU, extra: &[ExtraItem], has_new: bool) {
    let mut extra = extras_not_in(extra, &labels_of(hmenu));
    if has_new {
        extra.retain(|it| !matches!(it.id, MENU_NEW_FOLDER | MENU_NEW_TEXT));
    }
    if extra.is_empty() {
        return;
    }
    let (at, before, after) = extras_place(&separators_of(hmenu));
    let mut i = at as u32;
    // SAFETY: `hmenu` is a live menu of this thread, and every label is a zero-ended string that outlives its call
    unsafe {
        if before {
            let _ = InsertMenuW(hmenu, i, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
            i += 1;
        }
        for it in &extra {
            let label = crate::wide::wide(&it.label);
            let mut f = MF_BYPOSITION | MF_STRING;
            if !it.enabled {
                f |= MF_GRAYED;
            }
            let _ = InsertMenuW(hmenu, i, f, (EXTRA_BASE + it.id) as usize, PCWSTR(label.as_ptr()));
            i += 1;
        }
        if after {
            let _ = InsertMenuW(hmenu, i, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
        }
    }
}

/// Puts our own submenus at the very top of Windows' menu, with a line under them, less those it already has.
fn insert_subs(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU, subs: &[ExtraSub]) {
    let existing = labels_of(hmenu);
    let mut at = 0;
    for s in subs.iter().filter(|s| !existing.contains(&plain_label(&s.label))) {
        if insert_sub(hmenu, at, s) {
            at += 1;
        }
    }
    if at > 0 && !existing.is_empty() {
        // SAFETY: a live menu of this thread
        let _ = unsafe { InsertMenuW(hmenu, at, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null()) };
    }
}

/// One submenu, in front of the row `at`. The menu it is put in owns it: `DestroyMenu` of that one takes it along.
fn insert_sub(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU, at: u32, sub: &ExtraSub) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{CheckMenuRadioItem, MF_CHECKED, MF_POPUP};
    // SAFETY: both menus are live and this thread's, and every label is a zero-ended string that outlives its call
    unsafe {
        let Ok(own) = CreatePopupMenu() else { return false };
        for (i, row) in sub.rows.iter().enumerate() {
            let i = i as u32;
            match row {
                SubRow::Separator => {
                    let _ = InsertMenuW(own, i, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
                }
                SubRow::Item { id, label, enabled, mark } => {
                    let label = wide(label);
                    let mut f = MF_BYPOSITION | MF_STRING;
                    if !enabled {
                        f |= MF_GRAYED;
                    }
                    if *mark == SubMark::Check {
                        f |= MF_CHECKED;
                    }
                    let _ = InsertMenuW(own, i, f, (EXTRA_BASE + id) as usize, PCWSTR(label.as_ptr()));
                    if *mark == SubMark::Dot {
                        let _ = CheckMenuRadioItem(own, i, i, i, MF_BYPOSITION.0);
                    }
                }
                SubRow::Sub(s) => {
                    insert_sub(own, i, s);
                }
            }
        }
        let label = wide(&sub.label);
        let put = InsertMenuW(hmenu, at, MF_BYPOSITION | MF_STRING | MF_POPUP, own.0 as usize, PCWSTR(label.as_ptr())).is_ok();
        if !put {
            let _ = DestroyMenu(own);
        }
        put
    }
}

/// Which rows of a menu are separators, top to bottom.
fn separators_of(hmenu: windows::Win32::UI::WindowsAndMessaging::HMENU) -> Vec<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemInfoW, MENUITEMINFOW, MFT_SEPARATOR, MIIM_FTYPE};
    let n = unsafe { GetMenuItemCount(Some(hmenu)) }.max(0);
    (0..n)
        .map(|i| {
            let mut mii = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_FTYPE, ..Default::default() };
            // SAFETY: `mii` is a MENUITEMINFOW of the size it states, asked for its type only
            unsafe { GetMenuItemInfoW(hmenu, i as u32, true, &mut mii) }.is_ok() && mii.fType.contains(MFT_SEPARATOR)
        })
        .collect()
}

/// Where our own entries go in Windows' menu: the row they start at, and whether a separator goes before and after them.
///
/// WHY (issue 310): they were put at the very top, so the commands of the file's own type (Install, Mount, Open, Extract All: the
/// menu's first block, the ones people look for first) came second, below Copy path, Compress and Tag. They follow that block now.
fn extras_place(separators: &[bool]) -> (usize, bool, bool) {
    match separators.iter().position(|s| *s) {
        // (a menu that starts with a separator, or an empty one, has no first block to keep above them)
        Some(0) => (0, false, true),
        None if separators.is_empty() => (0, false, false),
        // below the first block: a separator of our own, and the menu's own one closes them
        Some(first) => (first, true, false),
        None => (separators.len(), true, false),
    }
}

/// A plain popup menu of app items at `screen` (no shell items). Returns the chosen id.
/// Call on the shell STA thread with its owner window.
pub fn show_simple(owner: HWND, screen: (i32, i32), items: &[ExtraItem]) -> Option<u32> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        for (i, it) in items.iter().enumerate() {
            if it.label == "-" {
                let _ = InsertMenuW(hmenu, i as u32, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null());
                continue;
            }
            let label = crate::wide::wide(&it.label);
            let mut f = MF_BYPOSITION | MF_STRING;
            if !it.enabled {
                f |= MF_GRAYED;
            }
            let _ = InsertMenuW(hmenu, i as u32, f, (EXTRA_BASE + it.id) as usize, PCWSTR(label.as_ptr()));
        }
        let cmd = track(owner, hmenu, (screen.0, screen.1));
        let _ = DestroyMenu(hmenu);
        let id = cmd.0 as u32;
        (id >= EXTRA_BASE).then(|| id - EXTRA_BASE)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn native_hidden_labels_keep_remaining_command_ids_and_clean_separators() {
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, InsertMenuW, MF_BYPOSITION, MF_SEPARATOR, MF_STRING};
        use windows::core::PCWSTR;
        // Real Win32 HMENU, no shell extension or file is invoked.
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            let rows = [
                (0, ""), (10, "&Open"), (0, ""), (42, "MediaInfo"), (0, ""),
                (77, "7-Zip"), (99, "MediaInfo details"), (0, ""), (0, ""),
            ];
            for (pos, (id, label)) in rows.into_iter().enumerate() {
                let text = crate::wide::wide(label);
                let flags = MF_BYPOSITION | if id == 0 { MF_SEPARATOR } else { MF_STRING };
                InsertMenuW(menu, pos as u32, flags, id, PCWSTR(text.as_ptr())).unwrap();
            }
            super::remove_hidden_labels(menu, &|_| false);
            assert_eq!(GetMenuItemCount(Some(menu)), rows.len() as i32);
            super::remove_hidden_labels(menu, &|raw| raw == "MediaInfo");
            assert_eq!(super::labels_of(menu), ["open", "", "7-zip", "mediainfo details"]);
            assert_eq!(GetMenuItemID(menu, 0), 10);
            assert_eq!(GetMenuItemID(menu, 2), 77);
            assert_eq!(GetMenuItemID(menu, 3), 99);
            super::remove_hidden_labels(menu, &|raw| raw == "MediaInfo");
            assert_eq!(GetMenuItemCount(Some(menu)), 4);
            DestroyMenu(menu).unwrap();
        }
    }

    #[test]
    fn native_hidden_labels_remove_only_named_parent_submenu() {
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, InsertMenuW, MF_BYPOSITION, MF_POPUP, MF_STRING};
        use windows::core::PCWSTR;
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            let sub = CreatePopupMenu().unwrap();
            let label = crate::wide::wide("Tools");
            InsertMenuW(menu, 0, MF_BYPOSITION | MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr())).unwrap();
            let keep = crate::wide::wide("Open");
            InsertMenuW(menu, 1, MF_BYPOSITION | MF_STRING, 20, PCWSTR(keep.as_ptr())).unwrap();
            super::remove_hidden_labels(menu, &|raw| raw == "Tools");
            assert_eq!(GetMenuItemCount(Some(menu)), 1);
            assert_eq!(GetMenuItemID(menu, 0), 20);
            DestroyMenu(menu).unwrap();
        }
    }

    /// Issue 2544: the shell's New > Folder is the app's only in a folder's menu (no items) where the app has rows of its own.
    #[test]
    fn only_the_commands_windows_asks_about_name_the_window_in_front() {
        assert!(["runas", "RunAs", "runasuser", "install", "repair", "uninstall"].iter().all(|v| asks_permission(v)));
        assert!(["", "open", "properties", "paste", "print", "Windows.ModernShare"].iter().all(|v| !asks_permission(v)));
    }

    #[test]
    fn the_shells_new_folder_is_ours_only_in_a_folders_own_menu() {
        let none: [std::path::PathBuf; 0] = [];
        assert!(super::new_folder_is_ours("NewFolder", &none, true));
        assert!(super::new_folder_is_ours("newfolder", &none, true));
        assert!(!super::new_folder_is_ours("NewFolder", &none, false), "a menu with no rows of the app's: the shell's stays");
        assert!(!super::new_folder_is_ours("NewFolder", &[std::path::PathBuf::from("C:/a")], true), "an item's menu has no New");
        assert!(!super::new_folder_is_ours("NewLink", &none, true));
    }

    /// Issue 2544: a New item that makes a file is known by its verb, the extension, in a folder's menu with the app's rows.
    #[test]
    fn a_new_file_item_is_known_by_its_extension_verb() {
        let none: [std::path::PathBuf; 0] = [];
        assert_eq!(super::new_file_ext(".txt", &none, true), Some("txt"));
        assert_eq!(super::new_file_ext(".docx", &none, true), Some("docx"));
        assert_eq!(super::new_file_ext(".txt", &none, false), None, "a menu with no rows of the app's");
        assert_eq!(super::new_file_ext(".txt", &[std::path::PathBuf::from("C:/a")], true), None, "an item's menu has no New");
        for verb in ["NewFolder", "NewLink", "open", "", ".", "..", ".tar.gz", "./x", ".\\x"] {
            assert_eq!(super::new_file_ext(verb, &none, true), None, "{verb:?}");
        }
    }

    /// The file a New item made is the one new name; none when nothing new came, or when two did (someone else wrote meanwhile).
    #[test]
    fn the_made_file_is_the_one_new_name() {
        let set = |names: &[&str]| names.iter().map(std::ffi::OsString::from).collect::<std::collections::HashSet<_>>();
        let before = set(&["New Text Document.txt", "notes.txt"]);
        assert_eq!(super::made_file(&before, set(&["New Text Document.txt", "notes.txt", "New Text Document (2).txt"])), Some("New Text Document (2).txt".into()));
        assert_eq!(super::made_file(&set(&[]), set(&["Nuevo documento de texto.txt"])), Some("Nuevo documento de texto.txt".into()));
        assert_eq!(super::made_file(&before, before.clone()), None);
        assert_eq!(super::made_file(&before, set(&["New Text Document.txt"])), None, "a file gone is not a file made");
        assert_eq!(super::made_file(&before, set(&["New Text Document.txt", "notes.txt", "a.txt", "b.txt"])), None);
    }

    fn leaf(id: u32, verb: &str, enabled: bool) -> ShellItem {
        ShellItem { id, label: format!("row{id}"), hint: None, mnemonic: None, verb: verb.into(), icon: None, enabled, checked: false, separator: false, children: Vec::new(), deferred: None }
    }

    #[test]
    fn query_flags_uses_async_verb_state_only_on_win11() {
        let win10 = super::query_flags(super::Place::Other, false, false);
        assert_eq!(win10 & super::CMF_ASYNCVERBSTATE, 0);
        assert_ne!(win10 & super::CMF_EXPLORE, 0);

        let win11 = super::query_flags(super::Place::Items, true, true);
        assert_ne!(win11 & super::CMF_ASYNCVERBSTATE, 0);
        assert_ne!(win11 & super::CMF_CANRENAME, 0);
        assert_ne!(win11 & super::CMF_EXTENDEDVERBS, 0);
    }

    /// Issue 6696: with CMF_EXPLORE, NVIDIA App leaves its row out of the desktop's menu.
    #[test]
    fn the_desktop_is_not_asked_for_as_a_folder_window() {
        let flags = super::query_flags(super::Place::Desktop, false, true);
        assert_eq!(flags & (super::CMF_EXPLORE | super::CMF_CANRENAME), 0);
        assert_ne!(flags & super::CMF_ASYNCVERBSTATE, 0);
    }

    #[test]
    fn state_wait_only_for_unexplained_grey_rows() {
        assert!(!needs_state_wait(&[leaf(1, "open", true), leaf(2, "paste", false)]));
        assert!(needs_state_wait(&[leaf(1, "open", true), leaf(2, "", false)]));
    }

    #[test]
    fn refresh_states_updates_enabled_and_checked_without_touching_deferred_submenus() {
        use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
        use windows::Win32::UI::WindowsAndMessaging::{
            InsertMenuItemW, MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFS_ENABLED, MIIM_CHECKMARKS, MIIM_ID, MIIM_STATE,
            MIIM_STRING, MIIM_SUBMENU, SetMenuItemInfoW,
        };
        use windows::core::PWSTR;
        unsafe {
            let hmenu = CreatePopupMenu().unwrap();
            let sub = CreatePopupMenu().unwrap();
            let deferred_sub = CreatePopupMenu().unwrap();
            let px = vec![0x80u8; 16 * 16 * 4];
            let icon_bmp = CreateBitmap(16, 16, 1, 32, Some(px.as_ptr() as *const _));

            let mut top_text = wide("Edit with Tool");
            let top = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 1,
                dwTypeData: PWSTR(top_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 0, true, &top).unwrap();

            let mut child_text = wide("Sub Action");
            let child = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 2,
                dwTypeData: PWSTR(child_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(sub, 0, true, &child).unwrap();
            let mut sub_text = wide("&More Tools");
            let sub_row = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_SUBMENU | MIIM_STRING,
                hSubMenu: sub,
                dwTypeData: PWSTR(sub_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 1, true, &sub_row).unwrap();

            // A deferred submenu shares the parsed label "More Tools" and holds a disabled placeholder with id 2;
            // refreshing states must skip the deferred HMENU so it cannot overwrite the expanded submenu's row.
            let mut def_text = wide("More Tools");
            let placeholder = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 2,
                dwTypeData: PWSTR(def_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(deferred_sub, 0, true, &placeholder).unwrap();
            let def_row = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_SUBMENU | MIIM_STRING,
                hSubMenu: deferred_sub,
                dwTypeData: PWSTR(def_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 2, true, &def_row).unwrap();

            // A checked row with a custom checkmark bitmap (7-Zip style) is an icon, not a standard tick.
            let mut bmp_text = wide("Custom Icon Row");
            let bmp_row = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING | MIIM_CHECKMARKS,
                fState: MFS_ENABLED | MFS_CHECKED,
                wID: 3,
                dwTypeData: PWSTR(bmp_text.as_mut_ptr()),
                hbmpChecked: icon_bmp,
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 3, true, &bmp_row).unwrap();

            let cm: IContextMenu = NoVerbs.into();
            let mut deferred = Vec::new();
            let mut items = read_menu(&cm, None, None, hmenu, 0, Some(&mut deferred));
            assert_eq!(deferred.len(), 1);
            assert!(needs_state_wait(&items));

            // Simulate async handlers enabling both the top-level row and the expanded submenu row, and ticking row 1.
            let enable_checked = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STATE,
                fState: MFS_ENABLED | MFS_CHECKED,
                ..Default::default()
            };
            SetMenuItemInfoW(hmenu, 0, true, &enable_checked).unwrap();
            let enable_only = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STATE,
                fState: MFS_ENABLED,
                ..Default::default()
            };
            SetMenuItemInfoW(sub, 0, true, &enable_only).unwrap();

            refresh_states(hmenu, &mut items, &deferred);

            assert!(items[0].enabled && items[0].checked);
            assert!(items[1].children[0].enabled && !items[1].children[0].checked);
            assert_eq!(items[2].deferred, Some(0));
            assert!(items[2].children.is_empty());
            assert!(items[3].enabled && !items[3].checked, "custom checkmark bitmap must not become a standard tick");
            assert!(!needs_state_wait(&items));

            let _ = DestroyMenu(hmenu);
            let _ = DeleteObject(HGDIOBJ(icon_bmp.0));
        }
    }

    #[test]
    fn refresh_states_keeps_same_id_scoped_to_its_menu_level() {
        use windows::Win32::UI::WindowsAndMessaging::{
            InsertMenuItemW, MENUITEMINFOW, MFS_DISABLED, MFS_ENABLED, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU,
        };
        use windows::core::PWSTR;
        unsafe {
            let hmenu = CreatePopupMenu().unwrap();
            let sub = CreatePopupMenu().unwrap();

            let mut top_text = wide("Pin to Start");
            let top = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_ENABLED,
                wID: 79,
                dwTypeData: PWSTR(top_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 0, true, &top).unwrap();

            // Duplicate id on the same level: first-match semantics must keep the first row's enabled state.
            let mut dup_text = wide("Duplicate Row");
            let dup = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 79,
                dwTypeData: PWSTR(dup_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 1, true, &dup).unwrap();

            let mut child_text = wide("Retrieving libraries...");
            let child = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 79,
                dwTypeData: PWSTR(child_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(sub, 0, true, &child).unwrap();
            let mut sub_text = wide("Include in library");
            let sub_row = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_SUBMENU | MIIM_STRING,
                hSubMenu: sub,
                dwTypeData: PWSTR(sub_text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 2, true, &sub_row).unwrap();

            let cm: IContextMenu = NoVerbs.into();
            let mut items = read_menu(&cm, None, None, hmenu, 0, None);
            refresh_states(hmenu, &mut items, &[]);

            assert!(items[0].enabled);
            assert!(items[1].enabled, "duplicate ids on one level keep first-match state");
            assert!(!items[2].children[0].enabled, "a top-level row with the same id must not enable a disabled submenu row");

            let _ = DestroyMenu(hmenu);
        }
    }

    #[test]
    fn pump_messages_for_dispatches_posted_menu_state_update() {
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, InsertMenuItemW, MENUITEMINFOW, MFS_DISABLED,
            MFS_ENABLED, MIIM_ID, MIIM_STATE, MIIM_STRING, PostMessageW, RegisterClassW, SetMenuItemInfoW, WM_APP,
            WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        use windows::core::PWSTR;

        const WM_ENABLE_ROW: u32 = WM_APP + 77;
        unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg == WM_ENABLE_ROW {
                let hmenu = HMENU(wp.0 as *mut _);
                let mii = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STATE,
                    fState: MFS_ENABLED,
                    ..Default::default()
                };
                let _ = unsafe { SetMenuItemInfoW(hmenu, 0, true, &mii) };
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class = wide("rustyfiles.CtxMenuStateTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(class.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap();
            let hmenu = CreatePopupMenu().unwrap();
            let mut text = wide("Async Verb");
            let row = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_ID | MIIM_STATE | MIIM_STRING,
                fState: MFS_DISABLED,
                wID: 5,
                dwTypeData: PWSTR(text.as_mut_ptr()),
                ..Default::default()
            };
            InsertMenuItemW(hmenu, 0, true, &row).unwrap();
            let cm: IContextMenu = NoVerbs.into();
            let mut items = read_menu(&cm, None, None, hmenu, 0, None);
            assert!(needs_state_wait(&items));

            let raw_hwnd = hwnd.0 as usize;
            let raw_hmenu = hmenu.0 as usize;
            let poster = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(15));
                let _ = PostMessageW(Some(HWND(raw_hwnd as *mut _)), WM_ENABLE_ROW, WPARAM(raw_hmenu), LPARAM(0));
            });

            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while needs_state_wait(&items) {
                let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else {
                    break;
                };
                if left < std::time::Duration::from_millis(1) {
                    refresh_states(hmenu, &mut items, &[]);
                    break;
                }
                pump_messages_for(left.min(std::time::Duration::from_millis(25)));
                refresh_states(hmenu, &mut items, &[]);
            }
            let _ = poster.join();
            let enabled = items[0].enabled;
            let still_waiting = needs_state_wait(&items);
            let _ = DestroyMenu(hmenu);
            let _ = DestroyWindow(hwnd);
            let _ = tx.send((enabled, still_waiting));
        });
        let (enabled, still_waiting) = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("test thread timed out");
        assert!(enabled, "posted message should enable the disabled row while pumping");
        assert!(!still_waiting);
    }
    #[test]
    fn only_a_single_shortcut_is_looked_into_for_open_file_location() {
        assert!(super::is_shortcut(std::path::Path::new("C:/Users/a/Desktop/Tool.lnk")));
        assert!(super::is_shortcut(std::path::Path::new("C:/x/Upper.LNK")));
        assert!(!super::is_shortcut(std::path::Path::new("C:/x/notes.txt")));
        assert!(super::shortcut_location(&[]).is_none());
        assert!(super::shortcut_location(&["a.lnk".into(), "b.lnk".into()]).is_none(), "several items: Windows' own command");
        assert!(super::shortcut_location(&["C:/no/such/folder/gone.lnk".into()]).is_none(), "an unreadable shortcut: Windows' own");
    }

    #[test]
    fn open_file_location_goes_to_a_file_that_is_not_a_shortcut_itself() {
        // (the shortcut's half reads the .lnk, which is COM: the shell thread's)
        let p = std::path::Path::new("C:/Users/a/Desktop/notes.txt");
        assert_eq!(super::open_location(p), p);
        assert_eq!(super::open_location(std::path::Path::new("C:/Users/a/Desktop/Builds")), std::path::PathBuf::from("C:/Users/a/Desktop/Builds"));
    }

    use super::{ExtraItem, extras_not_in, plain_label};

    #[test]
    fn the_classic_menu_keeps_our_new_rows_only_without_a_usable_new_submenu() {
        use windows::Win32::UI::WindowsAndMessaging::{InsertMenuItemW, MENUITEMINFOW, MFS_DISABLED, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU};
        use windows::core::PWSTR;

        let row = |id, label: &str| ExtraItem { id, label: label.into(), enabled: true };
        let ours = [row(MENU_NEW_FOLDER, "Yeni klasör\tCtrl+Shift+N"), row(MENU_NEW_TEXT, "Yeni metin belgesi"), row(3, "Yolu kopyala")];
        for (verb, submenu, enabled, hidden, keep) in [
            ("NeW", true, true, false, false),
            ("Other", true, true, false, true),
            ("New", false, true, false, true),
            ("New", true, false, false, true),
            ("New", true, true, true, true),
        ] {
            // SAFETY: the menu owns the submenu. The label lives until both are destroyed.
            unsafe {
                let menu = CreatePopupMenu().unwrap();
                let mut label = wide("新建(&W)");
                let mut item = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_ID | MIIM_STATE | MIIM_STRING | MIIM_SUBMENU,
                    dwTypeData: PWSTR(label.as_mut_ptr()),
                    wID: 18,
                    ..Default::default()
                };
                if submenu {
                    item.hSubMenu = CreatePopupMenu().unwrap();
                    // The placeholder Windows puts there until the submenu opens.
                    InsertMenuW(item.hSubMenu, 0, MF_BYPOSITION | MF_STRING, 21, PCWSTR(label.as_ptr())).unwrap();
                }
                if !enabled {
                    item.fState = MFS_DISABLED;
                }
                InsertMenuItemW(menu, 0, true, &item).unwrap();
                if hidden {
                    super::remove_hidden_labels(menu, &|raw| raw == "新建(&W)");
                }
                let has_new = has_new_submenu(menu, |offset| {
                    assert_eq!(offset, 17);
                    verb.into()
                });
                insert_extras(menu, &ours, has_new);
                let labels = labels_of(menu);
                DestroyMenu(menu).unwrap();
                assert_eq!(labels.contains(&plain_label(&ours[0].label)), keep);
                assert_eq!(labels.contains(&plain_label(&ours[1].label)), keep);
                assert!(labels.contains(&plain_label(&ours[2].label)));
            }
        }
    }

    /// Issue 446: Windows Terminal's "Open in &Terminal" is already in the menu, so ours ("Open in terminal") is not added again;
    /// the other rows are.
    #[test]
    fn a_row_windows_already_has_is_not_added_twice() {
        let row = |id, label: &str| ExtraItem { id, label: label.into(), enabled: true };
        let ours = [row(1, "Open in terminal"), row(2, "Copy path	Ctrl+Shift+C")];
        let windows = vec![plain_label("Open in &Terminal"), plain_label("Properties")];
        let kept: Vec<u32> = extras_not_in(&ours, &windows).iter().map(|e| e.id).collect();
        assert_eq!(kept, vec![2]);
        assert_eq!(plain_label("Yolu kopyala	Ctrl+Shift+C"), "yolu kopyala");
    }

    use super::*;

    #[test]
    fn labels() {
        assert_eq!(clean_label("&Open"), ("Open".to_string(), None));
        assert_eq!(clean_label("Save && Close\tCtrl+S"), ("Save & Close".to_string(), Some("Ctrl+S".to_string())));
        assert_eq!(clean_label("  Gönder  "), ("Gönder".to_string(), None));
        assert_eq!(parse_label("반디집(&G)"), ("반디집(G)".to_string(), None, Some('g')));
        assert_eq!(parse_label("반디뷰로 보기(&1)"), ("반디뷰로 보기(1)".to_string(), None, Some('1')));
        assert_eq!(parse_label("새 폴더.7z로 압축(&7)"), ("새 폴더.7z로 압축(7)".to_string(), None, Some('7')));
        assert_eq!(parse_label("Save && &Close\tCtrl+S"), ("Save & Close".to_string(), Some("Ctrl+S".to_string()), Some('c')));
        assert_eq!(parse_label("Save && Close"), ("Save & Close".to_string(), None, None));
        assert_eq!(parse_label("Rock & Roll"), ("Rock  Roll".to_string(), None, None));
        assert_eq!(parse_label("Trailing&"), ("Trailing".to_string(), None, None));
        // Punctuation can be an access key too. Issue 7219 is the backtick.
        assert_eq!(parse_label("Tool(&`)"), ("Tool(`)".to_string(), None, Some('`')));
    }

    #[test]
    fn damage_around_a_readable_name_is_not_shown() {
        // issue 5498: a verb registered as "�� EmEditor ��"
        for raw in ["\u{FFFD}\u{FFFD} EmEditor \u{FFFD}\u{FFFD}", "\u{FFFD}\u{FFFD} EmEditor", "EmEditor \u{FFFD}", " \u{FFFD} \u{FFFD}EmEditor\u{FFFD} "] {
            assert_eq!(readable_label(raw), "EmEditor", "{raw:?}");
        }
        assert_eq!(parse_label("\u{FFFD}\u{FFFD} Em&Editor \u{FFFD}\u{FFFD}\tCtrl+E"), ("EmEditor".to_string(), Some("Ctrl+E".to_string()), Some('e')));
        assert_eq!(parse_label("\u{FFFD}\u{FFFD} EmEditor(&E) \u{FFFD}\u{FFFD}"), ("EmEditor(E)".to_string(), None, Some('e')));
        // a lone surrogate becomes U+FFFD on the way from UTF-16
        assert_eq!(readable_label(&String::from_utf16_lossy(&[0xD800, 0x20, 0x41, 0x20, 0xDC00])), "A");
        // left as they are: damage inside the name, no name at all, no damage
        for raw in ["Em\u{FFFD}Editor", "\u{FFFD} Em\u{FFFD}Editor \u{FFFD}", "\u{FFFD}\u{FFFD}", "\u{FFFD} \u{FFFD}", "\u{FFFD} ... \u{FFFD}", "  EmEditor  ", "-", ""] {
            assert_eq!(readable_label(raw), raw, "{raw:?}");
        }
    }

    /// A context menu that knows no verbs: what [`read_menu`] needs to read a menu built here, with no shell object.
    #[windows::core::implement(IContextMenu)]
    struct NoVerbs;

    impl windows::Win32::UI::Shell::IContextMenu_Impl for NoVerbs_Impl {
        fn QueryContextMenu(&self, _: windows::Win32::UI::WindowsAndMessaging::HMENU, _: u32, _: u32, _: u32, _: u32) -> windows::core::HRESULT {
            E_NOTIMPL
        }
        fn InvokeCommand(&self, _: *const windows::Win32::UI::Shell::CMINVOKECOMMANDINFO) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
        fn GetCommandString(&self, _: usize, _: u32, _: *const u32, _: windows::core::PSTR, _: u32) -> windows::core::Result<()> {
            Err(E_NOTIMPL.into())
        }
    }

    #[test]
    fn a_damaged_menu_row_is_read_by_its_readable_name_and_keeps_its_id() {
        unsafe {
            let damaged = crate::wide::wide("\u{FFFD}\u{FFFD} Em&Editor \u{FFFD}\u{FFFD}");
            let hmenu = CreatePopupMenu().unwrap();
            InsertMenuW(hmenu, 0, MF_BYPOSITION | MF_STRING, 7, PCWSTR(damaged.as_ptr())).unwrap();
            // a submenu not filled yet repeats its parent's text, damage and all: still told as one to leave for later
            let sub = CreatePopupMenu().unwrap();
            InsertMenuW(sub, 0, MF_BYPOSITION | MF_STRING, 8, PCWSTR(damaged.as_ptr())).unwrap();
            InsertMenuW(hmenu, 1, MF_BYPOSITION | MF_STRING | windows::Win32::UI::WindowsAndMessaging::MF_POPUP, sub.0 as usize, PCWSTR(damaged.as_ptr())).unwrap();
            let cm: IContextMenu = NoVerbs.into();
            let mut later = Vec::new();
            let items = read_menu(&cm, None, None, hmenu, 0, Some(&mut later));
            let got: Vec<_> = items.iter().map(|i| (i.label.as_str(), i.id, i.mnemonic, i.deferred)).collect();
            assert_eq!(got, [("EmEditor", 7, Some('e'), None), ("EmEditor", 0, Some('e'), Some(0))]);
            let _ = DestroyMenu(hmenu);
        }
    }

    #[test]
    fn our_entries_follow_the_first_block_of_windows_menu() {
        // Install, Repair, Uninstall | Open with... | Properties: ours start at the first separator, with one of their own before
        assert_eq!(extras_place(&[false, false, false, true, false, true, false]), (3, true, false));
        // one block only: they close the menu
        assert_eq!(extras_place(&[false, false]), (2, true, false));
        // nothing above them to keep: at the top, as before
        assert_eq!(extras_place(&[true, false, false]), (0, false, true));
        assert_eq!(extras_place(&[]), (0, false, false));
    }

    #[test]
    fn our_entries_land_below_the_first_block_of_a_real_menu() {
        use super::{ExtraSub, SubMark, SubRow, insert_subs};
        use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemID, GetMenuState, GetSubMenu, MF_CHECKED};
        // a menu shaped like an installer package's: Install, Repair, Uninstall | Open with | Properties
        let rows = |hmenu| -> Vec<String> {
            use windows::Win32::UI::WindowsAndMessaging::{GetMenuStringW, MF_BYPOSITION};
            let separators = separators_of(hmenu);
            (0..separators.len())
                .map(|i| {
                    let mut buf = [0u16; 64];
                    let n = unsafe { GetMenuStringW(hmenu, i as u32, Some(&mut buf), MF_BYPOSITION) }.max(0) as usize;
                    if separators[i] { "-".to_string() } else { String::from_utf16_lossy(&buf[..n]) }
                })
                .collect()
        };
        unsafe {
            let hmenu = CreatePopupMenu().unwrap();
            for (i, label) in ["Install", "Repair", "Uninstall", "", "Open with", "", "Properties"].iter().enumerate() {
                let w = crate::wide::wide(label);
                let f = if label.is_empty() { MF_BYPOSITION | MF_SEPARATOR } else { MF_BYPOSITION | MF_STRING };
                InsertMenuW(hmenu, i as u32, f, i + 1, PCWSTR(w.as_ptr())).unwrap();
            }
            let extra = [ExtraItem { id: 1, label: "Copy path".into(), enabled: true }, ExtraItem { id: 2, label: "Tag...".into(), enabled: true }];
            insert_extras(hmenu, &extra, false);
            assert_eq!(rows(hmenu), ["Install", "Repair", "Uninstall", "-", "Copy path", "Tag...", "-", "Open with", "-", "Properties"]);
            // the desktop's own submenus: above all of it, and not a second one of a name that is there already
            let row = |id, label: &str, mark| SubRow::Item { id, label: label.into(), enabled: true, mark };
            let spacing = ExtraSub { label: "Spacing".into(), rows: vec![row(12, "Narrow", SubMark::Dot)] };
            let view = ExtraSub {
                label: "View".into(),
                rows: vec![row(10, "Large", SubMark::None), row(11, "Small", SubMark::Dot), SubRow::Separator, SubRow::Sub(spacing), row(13, "Align", SubMark::Check)],
            };
            insert_subs(hmenu, &[view, ExtraSub { label: "Open with".into(), rows: Vec::new() }]);
            let all = rows(hmenu);
            assert_eq!(all[..3], ["View", "-", "Install"]);
            assert_eq!(all.len(), 12);
            let sub = GetSubMenu(hmenu, 0);
            assert_eq!(rows(sub), ["Large", "Small", "-", "Spacing", "Align"]);
            let on = |m, i| GetMenuState(m, i, MF_BYPOSITION) & MF_CHECKED.0 != 0;
            assert_eq!([0, 1, 4].map(|i| on(sub, i)), [false, true, true]);
            assert_eq!(GetMenuItemID(sub, 1), super::EXTRA_BASE + 11);
            assert_eq!(rows(GetSubMenu(sub, 3)), ["Narrow"]);
            let _ = DestroyMenu(hmenu);
        }
    }

    #[test]
    fn an_icon_set_as_the_check_mark_bitmap_is_read() {
        use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HBITMAP, HGDIOBJ};
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemInfoW, InsertMenuItemW, MENUITEMINFOW, MFS_CHECKED, MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_ID, MIIM_STATE, MIIM_STRING,
        };
        unsafe {
            // 1) a 16x16 colour picture in hbmpUnchecked
            let px = vec![0x80u8; 16 * 16 * 4];
            let colour = CreateBitmap(16, 16, 1, 32, Some(px.as_ptr() as *const _));
            // 2) a 13x13 1-bit monochrome bitmap, as 7-Zip loads MenuLogo.bmp (issue 397), with alternating black/white bits
            let mono_bits: Vec<u16> = (0..13).map(|row| if row % 2 == 0 { 0xAAAA } else { 0x5555 }).collect();
            let mono = CreateBitmap(13, 13, 1, 1, Some(mono_bits.as_ptr() as *const _));
            let hmenu = CreatePopupMenu().unwrap();
            let insert = |pos: u32, checked: bool, unchecked_bm: HBITMAP, checked_bm: HBITMAP| {
                let mut label = crate::wide::wide("7-Zip");
                let mii = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_ID | MIIM_STRING | MIIM_STATE | MIIM_CHECKMARKS,
                    fState: if checked { MFS_CHECKED } else { Default::default() },
                    wID: pos + 1,
                    dwTypeData: windows::core::PWSTR(label.as_mut_ptr()),
                    hbmpUnchecked: unchecked_bm,
                    hbmpChecked: checked_bm,
                    ..Default::default()
                };
                InsertMenuItemW(hmenu, pos, true, &mii).unwrap();
            };
            insert(0, false, colour, HBITMAP::default());
            insert(1, false, mono, HBITMAP::default());
            // 3) a standard Windows checked item leaves both checkmark handles null -> no icon
            insert(2, true, HBITMAP::default(), HBITMAP::default());
            // 4) a checked item with an explicit checked bitmap uses hbmpChecked
            insert(3, true, HBITMAP::default(), colour);

            let info = |i: u32| {
                let mut mii = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_STATE | MIIM_BITMAP | MIIM_CHECKMARKS,
                    ..Default::default()
                };
                GetMenuItemInfoW(hmenu, i, true, &mut mii).unwrap();
                mii
            };
            let read = |i: u32| item_icon(&info(i));
            let icon = read(0).expect("the colour picture is the icon");
            assert_eq!((icon.width, icon.height), (16, 16));
            assert!(!icon.monochrome);

            let zip_icon = read(1).expect("7-Zip's 1-bit MenuLogo bitmap is read as an icon");
            assert_eq!((zip_icon.width, zip_icon.height), (13, 13));
            assert!(zip_icon.monochrome, "1-bit bitmap is flagged as monochrome mask");
            // Row 0 is 0xAAAA (MSB-first 1,0,1,0...): white (1-bit) pixels are transparent, black (0-bit) pixels are opaque
            assert_eq!(&zip_icon.bgra[0..4], &[0, 0, 0, 0], "1-bit white pixel is transparent");
            assert_eq!(&zip_icon.bgra[4..8], &[0, 0, 0, 255], "1-bit black pixel is opaque");
            assert!(zip_icon.bgra.chunks_exact(4).all(|p| p == [0, 0, 0, 0] || p == [0, 0, 0, 255]));

            assert!(read(2).is_none(), "a standard Windows check mark has null handles and yields no icon");
            let checked_icon = read(3).expect("checked item reads hbmpChecked");
            assert_eq!((checked_icon.width, checked_icon.height), (16, 16));
            assert!(!checked_icon.monochrome);
            // only the standard mark is a tick: not an unchecked item, nor one that shows its own picture
            assert_eq!([0, 1, 2, 3].map(|i| has_tick(&info(i))), [false, false, true, false]);

            let _ = DestroyMenu(hmenu);
            let _ = DeleteObject(HGDIOBJ(colour.0));
            let _ = DeleteObject(HGDIOBJ(mono.0));
        }
    }

    fn dump(items: &[ShellItem], depth: usize) {
        for i in items {
            if i.separator {
                println!("{}----", "  ".repeat(depth));
                continue;
            }
            println!(
                "{}[{}] {:?} verb={:?} icon={} enabled={}",
                "  ".repeat(depth),
                i.id,
                i.label,
                i.verb,
                i.icon.as_ref().map(|c| format!("{}x{}", c.width, c.height)).unwrap_or_default(),
                i.enabled
            );
            dump(&i.children, depth + 1);
        }
    }

    /// Manual: `RF_MENU_DUMP=<path> cargo test -p rf-win dump_shell_menu -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump_shell_menu() {
        let p = PathBuf::from(std::env::var("RF_MENU_DUMP").unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap()));
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let t0 = std::time::Instant::now();
            let item = build(owner, &ShellTarget::Items(vec![p.clone()].into()), false).map(|(_, v)| v);
            let t1 = t0.elapsed();
            let bg = build(owner, &ShellTarget::Background(p.parent().unwrap().to_path_buf()), false).map(|(_, v)| v);
            let _ = tx.send((item.map_err(|e| e.to_string()), t1, bg.map_err(|e| e.to_string()), t0.elapsed()));
        });
        let (item, t1, bg, t2) = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
        println!("== item menu ({t1:?})");
        dump(&item.unwrap(), 0);
        println!("== background menu ({t2:?} total)");
        dump(&bg.unwrap(), 0);
    }

    /// Issue 1198: the icon location a packaged app's "Open with" entry has names its package and its logo file; a program's does not.
    #[test]
    fn a_packaged_apps_icon_location_names_its_family_and_logo_file() {
        use super::package_icon_file;
        let paint = "@{Microsoft.Paint_11.2609.441.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.Paint/Files/Assets/PaintAppList.png}";
        assert_eq!(package_icon_file(paint), Some(("Microsoft.Paint_8wekyb3d8bbwe".into(), "Assets/PaintAppList.png".into())));
        let photos = "@{Microsoft.Windows.Photos_2608.1401.21.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.Windows.Photos/Files/Assets/Retail/PhotosAppList.png}";
        assert_eq!(package_icon_file(photos).map(|(_, f)| f), Some("Assets/Retail/PhotosAppList.png".into()));
        assert_eq!(package_icon_file(r"C:\Program Files\Krita (x64)\bin\krita.exe"), None);
        assert_eq!(package_icon_file("@{Broken?ms-resource://X/Files/a.png}"), None, "not a package full name");
        assert_eq!(package_icon_file("@{A_1.0.0.0_x64__p?ms-resource://A/Strings/Name}"), None, "a text, not a file");
    }

    #[test]
    fn a_descending_list_gives_the_shell_a_descending_sort_column() {
        use super::sort_direction;
        use windows::Win32::UI::Shell::{SORT_ASCENDING, SORT_DESCENDING};
        assert_eq!(sort_direction(true), SORT_ASCENDING);
        assert_eq!(sort_direction(false), SORT_DESCENDING);
    }

    #[test]
    fn the_view_lists_the_sort_column_first_and_name_once() {
        use super::{NAME_COLUMN, site_columns};
        use windows::Win32::Foundation::PROPERTYKEY;
        let date = PROPERTYKEY { fmtid: windows::core::GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac), pid: 14 };
        assert_eq!(site_columns(Some((date, false))), vec![date, NAME_COLUMN]);
        assert_eq!(site_columns(Some((NAME_COLUMN, false))), vec![NAME_COLUMN]);
        assert_eq!(site_columns(None), vec![NAME_COLUMN]);
    }

    #[test]
    fn the_only_selected_item_is_found_from_zero_and_none_past_it() {
        use super::selected_from;
        use windows::Win32::Foundation::{E_INVALIDARG, ERROR_NOT_FOUND};
        assert_eq!(selected_from(0), Ok(0));
        assert_eq!(selected_from(1), Err(ERROR_NOT_FOUND.to_hresult()));
        assert_eq!(selected_from(-1), Err(E_INVALIDARG));
    }

    #[test]
    fn open_with_is_for_the_items_one_extension() {
        use super::{ShellTarget, open_with_ext};
        use std::path::PathBuf;
        let items = |v: &[&str]| ShellTarget::Items(v.iter().map(PathBuf::from).collect::<Vec<_>>().into());
        assert_eq!(open_with_ext(&items(&[r"C:\a\x.JPG", r"C:\a\y.jpg"])), Some(".jpg".into()));
        assert_eq!(open_with_ext(&items(&[r"C:\a\x.jpg", r"C:\a\y.png"])), None);
        assert_eq!(open_with_ext(&items(&[r"C:\a\folder"])), None);
        assert_eq!(open_with_ext(&ShellTarget::Background(PathBuf::from(r"C:\a"))), None);
    }

    /// Issue 1198: only a picture without one transparent pixel is taken for a plated logo.
    #[test]
    fn only_an_icon_without_transparency_counts_as_plated() {
        use super::{ShellIcon, is_opaque};
        let icon = |alpha: &[u8], monochrome| ShellIcon {
            width: alpha.len() as u32,
            height: 1,
            bgra: alpha.iter().flat_map(|&a| [1, 2, 3, a]).collect(),
            monochrome,
        };
        assert!(is_opaque(&icon(&[255, 255], false)));
        assert!(!is_opaque(&icon(&[255, 0], false)));
        assert!(!is_opaque(&icon(&[255, 128], false)));
        assert!(!is_opaque(&icon(&[255, 255], true)), "a check-mark mask is tinted, not replaced");
    }

    /// Issue 4689: a network share (`\\server\share`) and a drive root have no `Path::parent`; their menu is built through their
    /// parent in the shell (the server, This PC), so they have Windows' rows ("Show more options", "Map network drive…") too.
    /// `\\localhost\C$` stands for a share: every PC has it, and the menu is built without opening it.
    #[test]
    fn a_share_and_a_drive_root_have_windows_menu() {
        use super::{ShellTarget, build};
        use std::path::PathBuf;
        for p in [r"\\localhost\C$", r"C:\"] {
            let p = PathBuf::from(p);
            assert!(p.parent().is_none(), "{} has no parent of its own", p.display());
            let (tx, rx) = std::sync::mpsc::channel();
            let item = p.clone();
            crate::sta::run(move |owner| {
                let _ = tx.send(build(owner, &ShellTarget::Items(vec![item].into()), false).map(|(_, v)| v.len()).map_err(|e| format!("{e:#}")));
            });
            let rows = rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
            assert!(rows.as_ref().is_ok_and(|n| *n > 0), "{}: {rows:?}", p.display());
        }
    }
}

#[cfg(test)]
mod items_of_several_folders {
    /// Issue 743: two files of the same name in two folders reach the shell as two files, each with its own folder.
    #[test]
    fn same_names_in_two_folders_stay_two_files() {
        use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL};
        use windows::Win32::System::Ole::{CF_HDROP, ReleaseStgMedium};
        use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
        crate::shell::ensure_com();
        let root = std::env::temp_dir().join(format!("rf-743-{}", std::process::id()));
        let (a, b) = (root.join("test1").join("same.pdf"), root.join("test2").join("same.pdf"));
        for p in [&a, &b] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let obj: IDataObject = super::ui_object_for_items(windows::Win32::Foundation::HWND::default(), &[a.clone(), b.clone()]).unwrap();
        let fmt = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let mut medium = unsafe { obj.GetData(&fmt) }.unwrap();
        let drop = HDROP(unsafe { medium.u.hGlobal.0 });
        let n = unsafe { DragQueryFileW(drop, u32::MAX, None) };
        let mut got = Vec::new();
        for i in 0..n {
            let mut buf = [0u16; 520];
            let len = unsafe { DragQueryFileW(drop, i, Some(&mut buf)) } as usize;
            got.push(std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        unsafe { ReleaseStgMedium(&mut medium) };
        // (each side in its full long form: the temp folder can come as an 8.3 short path, `RUNNER~1`, on one side and long on the other)
        let canon = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
        let (got, want): (Vec<String>, Vec<String>) = (got.iter().map(|p| canon(p)).collect(), vec![canon(&a), canon(&b)]);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, want);
    }
}

#[cfg(test)]
mod background_cascading_menus {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static UNIQUE: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            let pid = std::process::id();
            loop {
                let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!("rf-837-{tag}-{pid}-{n}"));
                match std::fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp dir {}: {e}", dir.display()),
                }
            }
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Removes only the uniquely named test subkey tree created by the test.
    struct RegTreeGuard(String);
    impl Drop for RegTreeGuard {
        fn drop(&mut self) {
            let _ = windows_registry::CURRENT_USER.remove_tree(&self.0);
        }
    }

    #[test]
    fn only_one_picture_is_made_the_background_by_us() {
        let one = [PathBuf::from(r"C:\x\a.jpg")];
        let two = [PathBuf::from(r"C:\x\a.jpg"), PathBuf::from(r"C:\x\b.jpg")];
        assert_eq!(super::wallpaper_is_ours("SetDesktopWallpaper", &one), Some(one[0].as_path()));
        assert_eq!(super::wallpaper_is_ours("setdesktopwallpaper", &two), None);
        assert_eq!(super::wallpaper_is_ours("open", &one), None);
    }

    struct SessionGuard(Option<u64>);
    impl SessionGuard {
        fn take(&mut self) -> u64 {
            self.0.take().expect("session already taken")
        }
    }
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            if let Some(id) = self.0.take() {
                super::release(id);
            }
        }
    }

    struct MenuGuard(windows::Win32::UI::WindowsAndMessaging::HMENU);
    impl Drop for MenuGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyMenu(self.0);
            }
        }
    }

    fn canon(p: &Path) -> anyhow::Result<String> {
        Ok(std::fs::canonicalize(p)?.to_string_lossy().to_lowercase())
    }

    fn item_path(item: &windows::Win32::UI::Shell::IShellItem) -> anyhow::Result<PathBuf> {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
        unsafe {
            let raw = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = raw.to_string();
            CoTaskMemFree(Some(raw.0 as *const _));
            Ok(PathBuf::from(s?))
        }
    }

    /// Issue 837: `BackgroundSite` answers `QueryService(IFolderView)`, `GetFolder`, and
    /// `Items(SVGIO_SELECTION, IID_IShellItemArray)` with the target folder, while rejecting
    /// unsupported services/IIDs and null pointers cleanly without touching the registry.
    #[test]
    fn background_site_serves_folder_view_and_enforces_com_contract() {
        use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL, E_POINTER, PROPERTYKEY, S_OK};
        use windows::Win32::System::Com::IServiceProvider;
        use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
        use windows::Win32::UI::Shell::{
            CM_ENUM_VISIBLE, IColumnManager, IFolderView, IFolderView2, IPersistIDList, IShellFolder, IShellItem, IShellItemArray, SHBindToObject,
            SHCreateItemFromIDList, SORTCOLUMN, SORT_DESCENDING,
            SVGIO_ALLVIEW, SVGIO_FLAG_VIEWORDER, SVGIO_SELECTION, _SVGIO,
        };
        use windows::core::PCWSTR;
        use windows::core::{GUID, IUnknown, Interface};

        let dir_guard = TempDirGuard::new("site");
        let dir = dir_guard.0.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |_| {
            let res = (|| -> anyhow::Result<()> {
                let pidl = super::parse(&dir)?;
                let sf: IShellFolder = unsafe { SHBindToObject(None, pidl.0, None)? };
                let item: IShellItem = unsafe { SHCreateItemFromIDList(pidl.0)? };
                let name = crate::wide::wide("System.ItemNameDisplay");
                let mut propkey = PROPERTYKEY::default();
                unsafe { PSGetPropertyKeyFromName(PCWSTR(name.as_ptr()), &mut propkey)? };
                let sp: IServiceProvider = super::BackgroundSite { folder: sf, folder_item: item.clone(), selection_item: item.clone(), sort: Some((propkey, false)) }.into();

                let fv: IFolderView = unsafe { sp.QueryService(&IFolderView::IID)? };
                let fv2: IFolderView2 = unsafe { sp.QueryService(&IFolderView2::IID)? };
                anyhow::ensure!(unsafe { fv2.GetSortColumnCount()? } == 1);
                let mut column = SORTCOLUMN::default();
                anyhow::ensure!(unsafe { (Interface::vtable(&fv2).GetSortColumns)(fv2.as_raw(), &mut column, 1) } == S_OK);
                anyhow::ensure!(column.propkey == propkey);
                anyhow::ensure!(column.direction == SORT_DESCENDING);

                // Issue 2098: what the Photos verb asks for beside the order. It passes null for the optional `pfAscending`, and gives
                // the folder up when the view has no ID list or no columns.
                let mut group = PROPERTYKEY::default();
                unsafe { fv2.GetGroupBy(&mut group, None)? };
                anyhow::ensure!(group == PROPERTYKEY::default());
                let list: IPersistIDList = fv.cast()?;
                let shown = super::Pidl(unsafe { list.GetIDList()? });
                let shown: IShellItem = unsafe { SHCreateItemFromIDList(shown.0)? };
                anyhow::ensure!(canon(&item_path(&shown)?)? == canon(&dir)?);
                let columns: IColumnManager = fv.cast()?;
                anyhow::ensure!(unsafe { columns.GetColumnCount(CM_ENUM_VISIBLE)? } == 1);
                let mut keys = [PROPERTYKEY::default(); 1];
                unsafe { columns.GetColumns(CM_ENUM_VISIBLE, &mut keys)? };
                anyhow::ensure!(keys[0] == propkey);

                let unk: IUnknown = unsafe { sp.QueryService(&IFolderView::IID)? };
                anyhow::ensure!(unk.cast::<IFolderView>().is_ok());

                let bogus = GUID::from_u128(0x1111_2222_3333_4444_5555_6666_7777_8888);
                anyhow::ensure!(unsafe { sp.QueryService::<IFolderView>(&bogus) }.is_err_and(|e| e.code() == E_NOINTERFACE));
                let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
                anyhow::ensure!(unsafe { (Interface::vtable(&sp).QueryService)(sp.as_raw(), &IFolderView::IID, &bogus, &mut raw) } == E_NOINTERFACE);
                anyhow::ensure!(raw.is_null());
                anyhow::ensure!(unsafe { (Interface::vtable(&sp).QueryService)(sp.as_raw(), std::ptr::null(), &IFolderView::IID, &mut raw) } == E_POINTER);

                let folder_item: IShellItem = unsafe { fv.GetFolder()? };
                anyhow::ensure!(canon(&item_path(&folder_item)?)? == canon(&dir)?);
                let _folder_sf: IShellFolder = unsafe { fv.GetFolder()? };

                let flags = _SVGIO(SVGIO_SELECTION.0 | SVGIO_FLAG_VIEWORDER.0);
                let arr: IShellItemArray = unsafe { fv.Items(flags)? };
                anyhow::ensure!(unsafe { arr.GetCount()? } == 1);
                let got_item = unsafe { arr.GetItemAt(0)? };
                anyhow::ensure!(canon(&item_path(&got_item)?)? == canon(&dir)?);

                anyhow::ensure!(unsafe { fv.Items::<IShellItemArray>(SVGIO_ALLVIEW) }.is_err_and(|e| e.code() == E_NOTIMPL));
                anyhow::ensure!(unsafe { fv.ItemCount(flags) }.is_err_and(|e| e.code() == E_NOTIMPL));
                Ok(())
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap().unwrap();
    }

    /// Issue 837: `menu_for_background` attaches a site that clears on drop, non-background targets
    /// never attach or clear a site, and session eviction beyond `MAX_SESSIONS` tears down cleanly.
    #[test]
    fn background_menu_attaches_and_clears_site_without_touching_item_menus() {
        use windows::Win32::System::Com::IServiceProvider;
        use windows::Win32::System::Ole::IObjectWithSite;
        use windows::Win32::UI::Shell::{IFolderView, IShellItemArray, SVGIO_FLAG_VIEWORDER, SVGIO_SELECTION, _SVGIO};
        use windows::core::Interface;

        let dir_guard = TempDirGuard::new("attach");
        let dir = dir_guard.0.clone();
        let file = dir.join("sample.txt");
        std::fs::write(&file, b"ok").unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let res = (|| -> anyhow::Result<()> {
                // 1) Background menu attaches our site and clears it when AttachedSite drops.
                let (cm, site) = super::menu_for_background(owner, &dir)?;
                anyhow::ensure!(site.is_some(), "menu_for_background should attach BackgroundSite");
                let ows: IObjectWithSite = cm.cast()?;
                let sp: IServiceProvider = unsafe { ows.GetSite()? };
                let fv: IFolderView = unsafe { sp.QueryService(&IFolderView::IID)? };
                let arr: IShellItemArray = unsafe { fv.Items(_SVGIO(SVGIO_SELECTION.0 | SVGIO_FLAG_VIEWORDER.0))? };
                anyhow::ensure!(canon(&item_path(&unsafe { arr.GetItemAt(0)? })?)? == canon(&dir)?);
                drop(fv);
                drop(sp);
                drop(site);
                anyhow::ensure!(unsafe { ows.GetSite::<IServiceProvider>() }.is_err(), "site should be cleared on drop");

                // 2) Items and One targets do not attach a site (so invoke_verb/build never clear theirs).
                let (_, _, items_site) = super::context_menu_for(owner, &super::ShellTarget::Items(vec![file.clone()].into()))?;
                anyhow::ensure!(items_site.is_none());
                let (_, _, one_site) = super::context_menu_for(owner, &super::ShellTarget::One(file))?;
                anyhow::ensure!(one_site.is_none());

                // 3) Building more than MAX_SESSIONS background menus evicts older sessions outside SESSIONS borrow.
                let mut ids = Vec::new();
                for _ in 0..=super::MAX_SESSIONS {
                    let (sid, _) = super::build(owner, &super::ShellTarget::Background(dir.clone()), false)?;
                    ids.push(sid);
                }
                for sid in ids {
                    super::release(sid);
                }
                Ok(())
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap().unwrap();
    }

    /// Manual HKCU end-to-end test (writes a temporary entry under
    /// `HKCU\Software\Classes\Directory\Background\shell` and removes it on exit):
    /// `cargo test -p rf-win subcommands_nested_shell_populates_and_invokes -- --ignored`
    #[test]
    #[ignore]
    fn subcommands_nested_shell_populates_and_invokes() {
        let pid = std::process::id();
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        let verb = format!("RustyFilesTest837Build{pid}_{n}");
        let label = format!("WinTerminalTest837Build{pid}_{n}");
        let base = format!(r"Software\Classes\Directory\Background\shell\{verb}");
        let _reg = RegTreeGuard(base.clone());

        let dir_guard = TempDirGuard::new("build");
        let dir = dir_guard.0.clone();
        let script = dir.join("record.ps1");
        std::fs::write(
            &script,
            "param([string]$d)\r\n[IO.File]::WriteAllText((Join-Path $d 'invoked.txt'), $d, [Text.UTF8Encoding]::new($false))\r\n",
        )
        .unwrap();
        let marker = dir.join("invoked.txt");

        let root_key = windows_registry::CURRENT_USER.create(&base).unwrap();
        root_key.set_string("MUIVerb", &label).unwrap();
        root_key.set_string("SubCommands", "").unwrap();
        let write_cmd = format!(
            "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File \"{}\" \"%V\"",
            script.display()
        );
        for (sub, title, cmd) in [
            ("01_open", "Open Terminal", "cmd.exe /d /c exit 0"),
            ("02_here", "Open Here", write_cmd.as_str()),
            ("03_admin", "Open As Admin", "cmd.exe /d /c exit 0"),
        ] {
            let sub_key = windows_registry::CURRENT_USER.create(&format!(r"{base}\shell\{sub}")).unwrap();
            sub_key.set_string("MUIVerb", title).unwrap();
            let cmd_key = windows_registry::CURRENT_USER.create(&format!(r"{base}\shell\{sub}\command")).unwrap();
            cmd_key.set_string("", cmd).unwrap();
        }

        let dir_for_sta = dir.clone();
        let label_for_sta = label.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let res = (|| -> anyhow::Result<Vec<String>> {
                let (session, items) = super::build(owner, &super::ShellTarget::Background(dir_for_sta), false)?;
                let mut guard = SessionGuard(Some(session));
                let parent = items
                    .iter()
                    .find(|it| it.label == label_for_sta)
                    .ok_or_else(|| anyhow::anyhow!("cascading parent {label_for_sta:?} missing from background menu"))?;
                let names: Vec<String> = parent.children.iter().map(|c| c.label.clone()).collect();
                let here_id = parent
                    .children
                    .iter()
                    .find(|c| c.label == "Open Here")
                    .map(|c| c.id)
                    .ok_or_else(|| anyhow::anyhow!("child 'Open Here' missing"))?;
                super::invoke(owner, guard.take(), here_id, (0, 0))?;
                Ok(names)
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        let child_names = rx.recv().unwrap().unwrap();
        assert_eq!(child_names, vec!["Open Terminal", "Open Here", "Open As Admin"]);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let written = loop {
            if let Ok(text) = std::fs::read_to_string(&marker)
                && !text.trim().is_empty()
            {
                break text;
            }
            if std::time::Instant::now() >= deadline {
                panic!("invoked child command did not write {}", marker.display());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert_eq!(canon(Path::new(written.trim())).unwrap(), canon(&dir).unwrap());
    }

    /// Manual HKCU end-to-end test for classic Shift+right-click `WM_INITMENUPOPUP`:
    /// `cargo test -p rf-win classic_initmenupopup_populates_subcommands_and_extended_key -- --ignored`
    #[test]
    #[ignore]
    fn classic_initmenupopup_populates_subcommands_and_extended_key() {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::Shell::{CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL, IContextMenu2, IContextMenu3};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreatePopupMenu, GetMenuItemCount, GetMenuItemInfoW, HMENU, MENUITEMINFOW, MIIM_STRING, MIIM_SUBMENU, WM_INITMENUPOPUP,
        };
        use windows::core::{Interface, PWSTR};

        let pid = std::process::id();
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        let nested_verb = format!("RustyFilesTest837Classic{pid}_{n}");
        let nested_label = format!("WinTerminalTest837Classic{pid}_{n}");
        let nested_base = format!(r"Software\Classes\Directory\Background\shell\{nested_verb}");
        let _reg_nested = RegTreeGuard(nested_base.clone());

        let k = windows_registry::CURRENT_USER.create(&nested_base).unwrap();
        k.set_string("MUIVerb", &nested_label).unwrap();
        k.set_string("SubCommands", "").unwrap();
        let sk = windows_registry::CURRENT_USER.create(&format!(r"{nested_base}\shell\01_one")).unwrap();
        sk.set_string("MUIVerb", "Classic Child One").unwrap();
        windows_registry::CURRENT_USER.create(&format!(r"{nested_base}\shell\01_one\command")).unwrap().set_string("", "cmd.exe /d /c exit 0").unwrap();

        let ext_verb = format!("RustyFilesTest837Ext{pid}_{n}");
        let ext_label = format!("WinTerminalTest837Ext{pid}_{n}");
        let ext_base = format!(r"Software\Classes\Directory\Background\shell\{ext_verb}");
        let ext_target = format!("RustyFilesTest837SubTarget{pid}_{n}");
        let ext_target_path = format!(r"Software\Classes\{ext_target}");
        let _reg_ext = RegTreeGuard(ext_base.clone());
        let _reg_target = RegTreeGuard(ext_target_path.clone());

        let ek = windows_registry::CURRENT_USER.create(&ext_base).unwrap();
        ek.set_string("MUIVerb", &ext_label).unwrap();
        ek.set_string("ExtendedSubCommandsKey", &ext_target).unwrap();
        let esk = windows_registry::CURRENT_USER.create(&format!(r"{ext_target_path}\shell\01_ext")).unwrap();
        esk.set_string("MUIVerb", "Extended Child One").unwrap();
        windows_registry::CURRENT_USER.create(&format!(r"{ext_target_path}\shell\01_ext\command")).unwrap().set_string("", "cmd.exe /d /c exit 0").unwrap();

        let dir_guard = TempDirGuard::new("classic");
        let dir = dir_guard.0.clone();

        let (nl, el) = (nested_label.clone(), ext_label.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let res = (|| -> anyhow::Result<(Vec<String>, Vec<String>)> {
                let (cm, _site) = super::menu_for_background(owner, &dir)?;
                unsafe {
                    let hmenu = MenuGuard(CreatePopupMenu()?);
                    cm.QueryContextMenu(hmenu.0, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE | CMF_EXTENDEDVERBS).ok()?;
                    let cm3: Option<IContextMenu3> = cm.cast().ok();
                    let cm2: Option<IContextMenu2> = cm.cast().ok();
                    let read_sub = |sub: HMENU| -> Vec<String> {
                        let mut out = Vec::new();
                        let n = GetMenuItemCount(Some(sub)).max(0);
                        for j in 0..n {
                            let mut buf = [0u16; 256];
                            let mut mii = MENUITEMINFOW {
                                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                                fMask: MIIM_STRING,
                                dwTypeData: PWSTR(buf.as_mut_ptr()),
                                cch: 255,
                                ..Default::default()
                            };
                            if GetMenuItemInfoW(sub, j as u32, true, &mut mii).is_ok() {
                                out.push(String::from_utf16_lossy(&buf[..(mii.cch as usize).min(buf.len())]));
                            }
                        }
                        out
                    };
                    let mut nested_children = Vec::new();
                    let mut ext_children = Vec::new();
                    let n = GetMenuItemCount(Some(hmenu.0)).max(0);
                    for i in 0..n {
                        let mut buf = [0u16; 256];
                        let mut mii = MENUITEMINFOW {
                            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                            fMask: MIIM_STRING | MIIM_SUBMENU,
                            dwTypeData: PWSTR(buf.as_mut_ptr()),
                            cch: 255,
                            ..Default::default()
                        };
                        if GetMenuItemInfoW(hmenu.0, i as u32, true, &mut mii).is_err() || mii.hSubMenu.is_invalid() {
                            continue;
                        }
                        let text = String::from_utf16_lossy(&buf[..(mii.cch as usize).min(buf.len())]);
                        if text == nl || text == el {
                            let (wp, lp) = (WPARAM(mii.hSubMenu.0 as usize), LPARAM(i as isize));
                            if let Some(c3) = &cm3 {
                                let mut r = LRESULT(0);
                                let _ = c3.HandleMenuMsg2(WM_INITMENUPOPUP, wp, lp, Some(&mut r));
                            } else if let Some(c2) = &cm2 {
                                let _ = c2.HandleMenuMsg(WM_INITMENUPOPUP, wp, lp);
                            }
                            let got = read_sub(mii.hSubMenu);
                            if text == nl {
                                nested_children = got;
                            } else {
                                ext_children = got;
                            }
                        }
                    }
                    Ok((nested_children, ext_children))
                }
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        let (nested_children, ext_children) = rx.recv().unwrap().unwrap();
        assert_eq!(nested_children, vec!["Classic Child One"]);
        assert_eq!(ext_children, vec!["Extended Child One"]);
    }

    /// Issue 4387 (pure): a folder selected on its own is the command's working directory, so a folder verb's `%V` gets that
    /// folder. A file, several items and a folder's empty area keep the folder that contains them.
    #[test]
    fn a_single_selected_folder_is_the_commands_working_directory() {
        use super::{ShellTarget, working_dir};
        let dir_guard = TempDirGuard::new("working-dir");
        let parent = dir_guard.0.join("parent");
        let folder = parent.join("my app");
        let other = parent.join("other");
        let file = parent.join("notes.txt");
        for d in [&folder, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(working_dir(&ShellTarget::Items(vec![folder.clone()].into())), Some(folder.clone()), "a single folder is its own");
        assert_eq!(working_dir(&ShellTarget::One(folder.clone())), Some(folder.clone()), "a single folder is its own");
        assert_eq!(working_dir(&ShellTarget::Items(vec![file.clone()].into())), Some(parent.clone()), "a file's folder holds it");
        assert_eq!(working_dir(&ShellTarget::One(file.clone())), Some(parent.clone()), "a file's folder holds it");
        assert_eq!(working_dir(&ShellTarget::Items(vec![file.clone(), folder.clone()].into())), Some(parent.clone()), "several items keep the folder");
        assert_eq!(working_dir(&ShellTarget::Items(vec![folder.clone(), other].into())), Some(parent.clone()), "several folders keep the folder");
        assert_eq!(working_dir(&ShellTarget::Background(folder.clone())), Some(folder.clone()), "the empty area is its folder");
        assert_eq!(working_dir(&ShellTarget::Items(Vec::new().into())), None);
        let missing = parent.join("gone");
        assert_eq!(working_dir(&ShellTarget::Items(vec![missing.clone()].into())), None, "an unreadable item names no directory");
        assert_eq!(working_dir(&ShellTarget::One(missing)), None, "an unreadable item names no directory");
    }

    /// Manual HKCU end-to-end test for issue 4387: a folder item's shell verb ("Open with Code", "Open with Zed": a
    /// `Directory\shell` command that uses `%V`) gets the selected folder itself — in `%V`, in `%1` and as its working directory
    /// — instead of the folder being viewed. Writes a uniquely named HKCU verb and removes it, with its script, at the end.
    /// `cargo test -p rf-win a_folder_items_shell_verb_gets_the_selected_folder -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn a_folder_items_shell_verb_gets_the_selected_folder() {
        let pid = std::process::id();
        let n = UNIQUE.fetch_add(1, Ordering::Relaxed);
        let verb = format!("RustyFilesTest4387{pid}_{n}");
        let label = format!("RustyFiles 4387 test {pid}_{n}");
        let base = format!(r"Software\Classes\Directory\shell\{verb}");
        let _reg = RegTreeGuard(base.clone());

        let dir_guard = TempDirGuard::new("4387");
        let parent = dir_guard.0.clone();
        // (a long name, so that this folder has no 8.3 short name to be handed around in its place on CI's temp folder)
        let selected = parent.join("a fairly long folder name my app 子 dépôt");
        std::fs::create_dir_all(&selected).unwrap();
        let script = parent.join("record.ps1");
        // (a UTF-8 BOM: Windows PowerShell 5.1 reads a script without one in the ANSI code page; the paths used here are non-ASCII)
        let body = [
            "\u{feff}",
            concat!(
                "param([string]$v, [string]$one)\r\n",
                "$text = $v + \"`n\" + $one + \"`n\" + (Get-Location).Path\r\n",
                "[IO.File]::WriteAllText((Join-Path $PSScriptRoot 'invoked.txt'), $text, [Text.UTF8Encoding]::new($false))\r\n",
            ),
        ]
        .concat();
        std::fs::write(&script, body).unwrap();
        let marker = parent.join("invoked.txt");
        let cmd = format!(
            "powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File \"{}\" \"%V\" \"%1\"",
            script.display()
        );
        let k = windows_registry::CURRENT_USER.create(&base).unwrap();
        k.set_string("MUIVerb", &label).unwrap();
        windows_registry::CURRENT_USER.create(&format!(r"{base}\command")).unwrap().set_string("", &cmd).unwrap();

        let label_for_sta = label.clone();
        let selected_for_sta = selected.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let res = (|| -> anyhow::Result<()> {
                let (session, items) = super::build(owner, &super::ShellTarget::Items(vec![selected_for_sta].into()), false)?;
                let mut guard = SessionGuard(Some(session));
                let row = items
                    .iter()
                    .find(|it| it.label == label_for_sta)
                    .ok_or_else(|| anyhow::anyhow!("{label_for_sta:?} is not in the folder's menu: {:?}", items.iter().map(|i| i.label.clone()).collect::<Vec<_>>()))?;
                anyhow::ensure!(row.id != 0, "the test verb has no command id");
                let id = row.id;
                super::invoke(owner, guard.take(), id, (0, 0))?;
                Ok(())
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap().unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let text = loop {
            if let Ok(text) = std::fs::read_to_string(&marker)
                && text.lines().count() >= 3
            {
                break text;
            }
            if std::time::Instant::now() >= deadline {
                panic!("the folder verb's command did not write {}", marker.display());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let lines: Vec<&str> = text.lines().collect();
        // (%V is what a folder verb's command asks for, %1 is the item itself. On this Windows 11 build %V was the selected folder
        // with the old working directory too; there it is the working-directory line that failed before this change.)
        let got = |i: usize| canon(Path::new(lines[i].trim_end_matches(['\\', '/']))).unwrap();
        let want = canon(&selected).unwrap();
        assert_eq!(got(0), want, "%V is the selected folder; the command wrote {text:?}");
        assert_eq!(got(1), want, "%1 is the selected folder; the command wrote {text:?}");
        assert_eq!(got(2), want, "the command's working directory is the selected folder; the command wrote {text:?}");
    }

    /// Issue 2544: the shell's New > Text Document, run from a folder's own menu as the classic menu runs it, makes its file and
    /// reports that file, so the app can open its rename box on it. Skipped where Windows' New menu has no Text Document.
    #[test]
    fn the_shells_new_text_document_reports_the_file_it_made() {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::Shell::{CMF_NORMAL, IContextMenu3};
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, GetSubMenu, WM_INITMENUPOPUP};
        use windows::core::Interface;

        let dir_guard = TempDirGuard::new("newtxt");
        let dir = dir_guard.0.clone();
        std::fs::write(dir.join("New Text Document.txt"), b"").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let res = (|| -> anyhow::Result<Option<super::MenuOutcome>> {
                let (cm, _site) = super::menu_for_background(owner, &dir)?;
                unsafe {
                    let hmenu = CreatePopupMenu()?;
                    cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, CMF_NORMAL).ok()?;
                    let cm3: IContextMenu3 = cm.cast()?;
                    // (the New menu is filled when it opens, as Windows fills it)
                    let mut txt = None;
                    for i in 0..GetMenuItemCount(Some(hmenu)) {
                        let sub = GetSubMenu(hmenu, i);
                        if sub.is_invalid() {
                            continue;
                        }
                        let mut r = LRESULT(0);
                        let _ = cm3.HandleMenuMsg2(WM_INITMENUPOPUP, WPARAM(sub.0 as usize), LPARAM(i as isize), Some(&mut r));
                        for j in 0..GetMenuItemCount(Some(sub)) {
                            let id = GetMenuItemID(sub, j);
                            if id != u32::MAX && id > 0 && super::verb_of(&cm, (id - 1) as usize) == ".txt" {
                                txt = Some(id);
                            }
                        }
                    }
                    let out = match txt {
                        Some(id) => Some(super::invoke_offset(owner, &cm, Some(&dir), &[], id - 1, (0, 0), false, true)?),
                        None => None,
                    };
                    let _ = DestroyMenu(hmenu);
                    Ok(out)
                }
            })();
            let _ = tx.send(res.map_err(|e| format!("{e:#}")));
        });
        let Some(outcome) = rx.recv().unwrap().unwrap() else {
            eprintln!("this Windows has no New > Text Document: skipped");
            return;
        };
        let super::MenuOutcome::NewFile(made) = outcome else { panic!("{outcome:?}") };
        assert!(made.is_file(), "{}", made.display());
        assert_eq!(made.parent(), Some(dir_guard.0.as_path()));
        assert_ne!(made.file_name().unwrap(), "New Text Document.txt", "the file that was there before is not the new one");
        assert!(made.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")));
    }

    #[test]
    fn windows_terminal_s_classic_verb_is_known() {
        assert!(super::is_windows_terminal_verb("{9F156763-7844-4DC4-B2B1-901F640F5155}"));
        assert!(super::is_windows_terminal_verb("{02db545a-3e20-46de-83a5-1329b1e88b6b}"));
        assert!(!super::is_windows_terminal_verb("open"));
    }
}
