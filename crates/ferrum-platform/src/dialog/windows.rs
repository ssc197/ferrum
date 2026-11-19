//! Windows: the common item dialog (`IFileOpenDialog` / `IFileSaveDialog`), hand-written
//! COM over `windows-sys` (which has the functions and GUIDs but no interface vtables).
//!
//! Only the vtable slots we call are typed; the others are `usize` placeholders that keep
//! the slot positions. The slot order is the one in `shobjidl_core.h` (IUnknown, then
//! IModalWindow::Show, then IFileDialog, then IFileOpenDialog). `tests::vtables_match`
//! calls every typed slot except `Show` on real objects (no window appears) to check it.
//!
//! The dialog runs on the service's own thread, initialised as a single-threaded apartment
//! (`COINIT_APARTMENTTHREADED`), owned by the app window (the owner is disabled while it is
//! up, like every modal system dialog). `close_thread_windows` posts `WM_CLOSE` to the
//! dialog thread's windows (quit while a dialog is open).

use super::{BackendAnswer, DialogBackend, DialogControl, DialogKind, DialogRequest, DialogResult, ParentWindow};
use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows_sys::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows_sys::Win32::UI::Shell::{SHCreateItemFromParsingName, SIGDN_FILESYSPATH};
use windows_sys::core::{BOOL, GUID, HRESULT, PCWSTR, PWSTR};

const CLSID_FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
const CLSID_FILE_SAVE_DIALOG: GUID = GUID::from_u128(0xc0b4e2f3_ba21_4773_8dba_335ec946eb8b);
const IID_IFILE_OPEN_DIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
const IID_IFILE_SAVE_DIALOG: GUID = GUID::from_u128(0x84bccd23_5fde_4cdb_aea4_af64b83d78ab);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
#[cfg(test)]
const IID_ISHELL_ITEM_ARRAY: GUID = GUID::from_u128(0xb63ea76d_1f85_456f_a19c_48159efa858b);

const FOS_OVERWRITEPROMPT: u32 = 0x2;
const FOS_NOCHANGEDIR: u32 = 0x8;
const FOS_PICKFOLDERS: u32 = 0x20;
const FOS_FORCEFILESYSTEM: u32 = 0x40;
const FOS_ALLOWMULTISELECT: u32 = 0x200;
const FOS_PATHMUSTEXIST: u32 = 0x800;
const FOS_FILEMUSTEXIST: u32 = 0x1000;
/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)`.
const HR_CANCELLED: HRESULT = 0x800704C7u32 as HRESULT;
const RPC_E_CHANGED_MODE: HRESULT = 0x80010106u32 as HRESULT;

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// IFileDialog (+ IModalWindow::Show), then IFileOpenDialog's two methods.
#[repr(C)]
struct IFileDialogVtbl {
    unknown: IUnknownVtbl,
    show: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
    set_file_types: unsafe extern "system" fn(*mut c_void, u32, *const COMDLG_FILTERSPEC) -> HRESULT,
    set_file_type_index: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    get_file_type_index: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    _advise: usize,
    _unadvise: usize,
    set_options: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    _set_default_folder: usize,
    set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    _get_folder: usize,
    _get_current_selection: usize,
    set_file_name: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    get_file_name: unsafe extern "system" fn(*mut c_void, *mut PWSTR) -> HRESULT,
    set_title: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    _set_ok_button_label: usize,
    _set_file_name_label: usize,
    get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    _add_place: usize,
    _set_default_extension: usize,
    _close: usize,
    _set_client_guid: usize,
    _clear_client_data: usize,
    _set_filter: usize,
    /// IFileOpenDialog only (never called on a save dialog).
    get_results: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct IShellItemVtbl {
    unknown: IUnknownVtbl,
    _bind_to_handler: usize,
    _get_parent: usize,
    get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut PWSTR) -> HRESULT,
    _get_attributes: usize,
    _compare: usize,
}

#[repr(C)]
struct IShellItemArrayVtbl {
    unknown: IUnknownVtbl,
    _bind_to_handler: usize,
    _get_property_store: usize,
    _get_property_description_list: usize,
    _get_attributes: usize,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
    get_item_at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    _enum_items: usize,
}

/// An owned COM interface pointer of vtable type `V` (released on drop).
struct Com<V> {
    ptr: *mut c_void,
    _v: std::marker::PhantomData<V>,
}

impl<V> Com<V> {
    /// SAFETY: `ptr` is a non-null interface pointer whose vtable starts with `V`'s layout,
    /// and we own one reference to it.
    unsafe fn from_raw(ptr: *mut c_void) -> Option<Com<V>> {
        (!ptr.is_null()).then_some(Com { ptr, _v: std::marker::PhantomData })
    }
    fn vtbl(&self) -> &V {
        // SAFETY: a COM object's first field is its vtable pointer (per `from_raw`).
        unsafe { &**(self.ptr as *const *const V) }
    }
}

impl<V> Drop for Com<V> {
    fn drop(&mut self) {
        // SAFETY: every vtable starts with IUnknown; we own one reference.
        unsafe {
            let unk = &**(self.ptr as *const *const IUnknownVtbl);
            (unk.release)(self.ptr);
        }
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    crate::wide(s)
}

fn hr_err(what: &str, hr: HRESULT) -> String {
    format!("{what} failed (0x{:08X})", hr as u32)
}

/// SAFETY: `p` is a CoTaskMem-allocated NUL-terminated UTF-16 string (or null); freed here.
unsafe fn take_cotask_string(p: PWSTR) -> Option<OsString> {
    if p.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated per contract.
    let len = unsafe { (0..).take_while(|&i| *p.add(i) != 0).count() };
    // SAFETY: `len` u16s are readable.
    let s = OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) });
    // SAFETY: allocated by the shell with CoTaskMemAlloc.
    unsafe { CoTaskMemFree(p as *const c_void) };
    Some(s)
}

fn item_path(item: &Com<IShellItemVtbl>) -> Result<PathBuf, String> {
    let mut name: PWSTR = std::ptr::null_mut();
    // SAFETY: valid IShellItem; out pointer to a PWSTR.
    let hr = unsafe { (item.vtbl().get_display_name)(item.ptr, SIGDN_FILESYSPATH, &mut name) };
    if hr < 0 {
        return Err(hr_err("IShellItem::GetDisplayName", hr));
    }
    // SAFETY: GetDisplayName allocates with CoTaskMemAlloc.
    let s = unsafe { take_cotask_string(name) }.ok_or("empty path")?;
    let p = PathBuf::from(s);
    if p.as_os_str().to_string_lossy().chars().any(char::is_control) {
        return Err("the dialog returned a path with control characters".into());
    }
    Ok(p)
}

fn shell_item(path: &std::path::Path) -> Option<Com<IShellItemVtbl>> {
    let w = wide(path.as_os_str());
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: NUL-terminated path; no bind context; out pointer receives an IShellItem.
    let hr = unsafe { SHCreateItemFromParsingName(w.as_ptr(), std::ptr::null_mut(), &IID_ISHELL_ITEM, &mut out) };
    // SAFETY: on success `out` holds one IShellItem reference.
    if hr >= 0 { unsafe { Com::from_raw(out) } } else { None }
}

/// COM initialised for this thread as STA (uninitialised on drop).
struct Apartment;

impl Apartment {
    fn enter() -> Result<Apartment, String> {
        // SAFETY: reserved must be null; per-thread initialisation.
        let hr = unsafe { CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) };
        if hr == RPC_E_CHANGED_MODE || hr < 0 {
            return Err(hr_err("CoInitializeEx", hr));
        }
        Ok(Apartment)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx of this thread.
        unsafe { CoUninitialize() };
    }
}

fn create_dialog(save: bool) -> Result<Com<IFileDialogVtbl>, String> {
    let (clsid, iid) = if save { (CLSID_FILE_SAVE_DIALOG, IID_IFILE_SAVE_DIALOG) } else { (CLSID_FILE_OPEN_DIALOG, IID_IFILE_OPEN_DIALOG) };
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: in-process server, no aggregation; out pointer receives the interface.
    let hr = unsafe { CoCreateInstance(&clsid, std::ptr::null_mut(), CLSCTX_INPROC_SERVER, &iid, &mut out) };
    if hr < 0 {
        return Err(hr_err("CoCreateInstance(FileDialog)", hr));
    }
    // SAFETY: success: one reference to an IFileOpenDialog / IFileSaveDialog, whose vtable
    // begins with IFileDialog's (IFileSaveDialog's own methods are never called).
    unsafe { Com::from_raw(out) }.ok_or_else(|| "CoCreateInstance returned null".into())
}

/// Configure (but do not show) a dialog for `req`. Returns the filter buffers that must
/// outlive `Show`.
fn configure(d: &Com<IFileDialogVtbl>, req: &DialogRequest) -> Result<Vec<Vec<u16>>, String> {
    let v = d.vtbl();
    let mut opts = 0u32;
    // SAFETY: valid dialog; out pointer.
    let hr = unsafe { (v.get_options)(d.ptr, &mut opts) };
    if hr < 0 {
        return Err(hr_err("GetOptions", hr));
    }
    opts |= FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST;
    match &req.kind {
        DialogKind::OpenFolder => opts |= FOS_PICKFOLDERS,
        DialogKind::OpenFile { multiple } => {
            opts |= FOS_FILEMUSTEXIST;
            if *multiple {
                opts |= FOS_ALLOWMULTISELECT;
            }
        }
        DialogKind::SaveFile { .. } => opts |= FOS_OVERWRITEPROMPT,
    }
    // SAFETY: valid dialog.
    let hr = unsafe { (v.set_options)(d.ptr, opts) };
    if hr < 0 {
        return Err(hr_err("SetOptions", hr));
    }
    if !req.title.is_empty() {
        let t = wide(OsStr::new(&req.title));
        // SAFETY: NUL-terminated title, copied by the dialog.
        unsafe { (v.set_title)(d.ptr, t.as_ptr()) };
    }
    if let Some(dir) = &req.start_dir
        && let Some(item) = shell_item(dir)
    {
        // SAFETY: valid dialog and shell item (the dialog takes its own reference).
        unsafe { (v.set_folder)(d.ptr, item.ptr) };
    }
    if let DialogKind::SaveFile { suggested_name } = &req.kind
        && !suggested_name.is_empty()
    {
        let n = wide(OsStr::new(suggested_name));
        // SAFETY: NUL-terminated name, copied by the dialog.
        unsafe { (v.set_file_name)(d.ptr, n.as_ptr()) };
    }
    let mut bufs = Vec::new();
    if !matches!(req.kind, DialogKind::OpenFolder) && !req.filters.is_empty() {
        let mut pairs: Vec<(String, String)> = req
            .filters
            .iter()
            .filter_map(|(n, exts)| {
                let p: Vec<String> = exts.iter().map(|e| super::wsl::clean_ext(e)).filter(|e| !e.is_empty()).map(|e| format!("*.{e}")).collect();
                (!p.is_empty()).then(|| (format!("{n} ({})", p.join(", ")), p.join(";")))
            })
            .collect();
        if !pairs.is_empty() {
            pairs.push(("All files (*.*)".into(), "*.*".into()));
            for (n, s) in &pairs {
                bufs.push(wide(OsStr::new(n)));
                bufs.push(wide(OsStr::new(s)));
            }
            let specs: Vec<COMDLG_FILTERSPEC> = bufs.chunks(2).map(|c| COMDLG_FILTERSPEC { pszName: c[0].as_ptr(), pszSpec: c[1].as_ptr() }).collect();
            // SAFETY: `specs` points into `bufs`, alive for this call (the dialog copies them).
            unsafe { (v.set_file_types)(d.ptr, specs.len() as u32, specs.as_ptr()) };
        }
    }
    Ok(bufs)
}

fn results(d: &Com<IFileDialogVtbl>, req: &DialogRequest) -> Result<Vec<PathBuf>, String> {
    let v = d.vtbl();
    if matches!(req.kind, DialogKind::OpenFile { multiple: true }) {
        let mut arr: *mut c_void = std::ptr::null_mut();
        // SAFETY: an IFileOpenDialog (multiple only exists for open dialogs).
        let hr = unsafe { (v.get_results)(d.ptr, &mut arr) };
        if hr < 0 {
            return Err(hr_err("GetResults", hr));
        }
        // SAFETY: success: one IShellItemArray reference.
        let arr: Com<IShellItemArrayVtbl> = unsafe { Com::from_raw(arr) }.ok_or("null result")?;
        return array_paths(&arr);
    }
    let mut item: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid dialog; out pointer.
    let hr = unsafe { (v.get_result)(d.ptr, &mut item) };
    if hr < 0 {
        return Err(hr_err("GetResult", hr));
    }
    // SAFETY: success: one IShellItem reference.
    let item: Com<IShellItemVtbl> = unsafe { Com::from_raw(item) }.ok_or("null result")?;
    Ok(vec![item_path(&item)?])
}

fn array_paths(arr: &Com<IShellItemArrayVtbl>) -> Result<Vec<PathBuf>, String> {
    let mut n = 0u32;
    // SAFETY: valid array; out pointer.
    let hr = unsafe { (arr.vtbl().get_count)(arr.ptr, &mut n) };
    if hr < 0 {
        return Err(hr_err("GetCount", hr));
    }
    let mut out = Vec::new();
    for i in 0..n.min(10_000) {
        let mut it: *mut c_void = std::ptr::null_mut();
        // SAFETY: index < count; out pointer.
        let hr = unsafe { (arr.vtbl().get_item_at)(arr.ptr, i, &mut it) };
        if hr < 0 {
            return Err(hr_err("GetItemAt", hr));
        }
        // SAFETY: success: one IShellItem reference.
        let it: Com<IShellItemVtbl> = unsafe { Com::from_raw(it) }.ok_or("null item")?;
        out.push(item_path(&it)?);
    }
    Ok(out)
}

pub struct ComBackend;

impl DialogBackend for ComBackend {
    fn run(&self, req: &DialogRequest, ctl: &DialogControl) -> BackendAnswer {
        // SAFETY: no preconditions.
        ctl.set_thread(Some(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() }));
        let r = show(req, ctl);
        ctl.set_thread(None);
        match r {
            Ok(Some(paths)) => BackendAnswer::new("windows", DialogResult::Picked(paths), matches!(req.kind, DialogKind::SaveFile { .. })),
            Ok(None) => BackendAnswer::new("windows", DialogResult::Cancelled, false),
            Err(e) => BackendAnswer::unavailable("windows", e),
        }
    }

    fn focus(&self, ctl: &DialogControl) {
        if let Some(t) = ctl.thread() {
            for_thread_windows(t, |h| {
                // SAFETY: a window handle enumerated just now (calls fail harmlessly if gone).
                unsafe {
                    if windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(h) != 0 {
                        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h);
                    }
                }
            });
        }
    }
}

fn show(req: &DialogRequest, ctl: &DialogControl) -> Result<Option<Vec<PathBuf>>, String> {
    let _apt = Apartment::enter()?;
    let d = create_dialog(matches!(req.kind, DialogKind::SaveFile { .. }))?;
    let _bufs = configure(&d, req)?;
    if ctl.is_cancelled() {
        return Ok(None);
    }
    let owner: HWND = match req.parent {
        ParentWindow::Win32(h) => h as HWND,
        _ => std::ptr::null_mut(),
    };
    // SAFETY: valid dialog; `owner` is our window (or null); modal loop on this thread.
    let hr = unsafe { (d.vtbl().show)(d.ptr, owner) };
    if hr == HR_CANCELLED || ctl.is_cancelled() {
        return Ok(None);
    }
    if hr < 0 {
        return Err(hr_err("IFileDialog::Show", hr));
    }
    results(&d, req).map(Some)
}

fn for_thread_windows(thread: u32, mut f: impl FnMut(HWND)) {
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the `&mut dyn FnMut` passed below, alive for the enumeration.
        let f = unsafe { &mut *(l as *mut &mut dyn FnMut(HWND)) };
        f(h);
        1
    }
    let mut dynf: &mut dyn FnMut(HWND) = &mut f;
    // SAFETY: synchronous enumeration; the callback only uses `dynf` during the call.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::EnumThreadWindows(thread, Some(cb), &mut dynf as *mut &mut dyn FnMut(HWND) as LPARAM);
    }
}

/// Ask every top-level window of `thread` (the dialog) to close: the dialog then returns
/// "cancelled". Never blocks (PostMessage).
pub fn close_thread_windows(thread: u32) {
    for_thread_windows(thread, |h| {
        // SAFETY: posting to a window handle enumerated just now (fails harmlessly if gone).
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h, windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE, 0, 0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every typed vtable slot except `Show` is called on real objects (nothing is shown):
    /// a wrong slot order would fail or crash here.
    #[test]
    fn vtables_match() {
        let _apt = Apartment::enter().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a b.txt");
        std::fs::write(&f, "").unwrap();
        for save in [false, true] {
            let d = create_dialog(save).unwrap();
            let req = DialogRequest {
                kind: if save { DialogKind::SaveFile { suggested_name: "name.txt".into() } } else { DialogKind::OpenFile { multiple: true } },
                title: "Title".into(),
                start_dir: Some(dir.path().to_path_buf()),
                filters: vec![("Rust".into(), vec!["rs".into()]), ("Text".into(), vec!["txt".into(), "md".into()])],
                ..Default::default()
            };
            let _b = configure(&d, &req).unwrap();
            let mut opts = 0;
            // SAFETY: test of the slots on a live dialog.
            unsafe { assert!((d.vtbl().get_options)(d.ptr, &mut opts) >= 0) };
            assert_ne!(opts & FOS_FORCEFILESYSTEM, 0);
            assert_eq!(opts & FOS_OVERWRITEPROMPT != 0, save);
            assert_eq!(opts & FOS_ALLOWMULTISELECT != 0, !save);
            let mut idx = 0;
            // SAFETY: as above.
            unsafe {
                assert!((d.vtbl().set_file_type_index)(d.ptr, 2) >= 0);
                assert!((d.vtbl().get_file_type_index)(d.ptr, &mut idx) >= 0);
            }
            assert_eq!(idx, 2);
            if save {
                let mut name: PWSTR = std::ptr::null_mut();
                // SAFETY: as above; the name is CoTaskMem-allocated.
                unsafe { assert!((d.vtbl().get_file_name)(d.ptr, &mut name) >= 0) };
                // SAFETY: from GetFileName.
                assert_eq!(unsafe { take_cotask_string(name) }.unwrap(), "name.txt");
            }
            let mut item: *mut c_void = std::ptr::null_mut();
            // SAFETY: before Show there is no result: an error, not a crash.
            assert!(unsafe { (d.vtbl().get_result)(d.ptr, &mut item) } < 0);
            if !save {
                // SAFETY: as above.
                assert!(unsafe { (d.vtbl().get_results)(d.ptr, &mut item) } < 0);
            }
        }
        let folder = create_dialog(false).unwrap();
        let _ = configure(&folder, &DialogRequest { kind: DialogKind::OpenFolder, ..Default::default() }).unwrap();
        let mut opts = 0;
        // SAFETY: as above.
        unsafe { (folder.vtbl().get_options)(folder.ptr, &mut opts) };
        assert_ne!(opts & FOS_PICKFOLDERS, 0);
        // IShellItem / IShellItemArray slots.
        let item = shell_item(&f).unwrap();
        // TEMP may be an 8.3 short path (`NAME~1`); the shell returns the long one.
        let same = |a: &std::path::Path| crate::paths::canonicalize(a).unwrap() == crate::paths::canonicalize(&f).unwrap();
        assert!(same(&item_path(&item).unwrap()));
        let mut arr: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid item; out pointer receives an IShellItemArray.
        let hr = unsafe { windows_sys::Win32::UI::Shell::SHCreateShellItemArrayFromShellItem(item.ptr, &IID_ISHELL_ITEM_ARRAY, &mut arr) };
        assert!(hr >= 0);
        // SAFETY: success: one reference.
        let arr: Com<IShellItemArrayVtbl> = unsafe { Com::from_raw(arr) }.unwrap();
        let all = array_paths(&arr).unwrap();
        assert_eq!(all.len(), 1);
        assert!(same(&all[0]));
        // QueryInterface / AddRef through the IUnknown slots.
        let mut again: *mut c_void = std::ptr::null_mut();
        // SAFETY: valid item; QI for its own interface adds a reference that `Com` releases.
        let hr = unsafe { (item.vtbl().unknown.query_interface)(item.ptr, &IID_ISHELL_ITEM, &mut again) };
        assert!(hr >= 0);
        // SAFETY: success: one reference.
        drop(unsafe { Com::<IShellItemVtbl>::from_raw(again) });
        // SAFETY: AddRef then Release keeps the count balanced.
        unsafe {
            (item.vtbl().unknown.add_ref)(item.ptr);
            (item.vtbl().unknown.release)(item.ptr);
        }
    }

    #[test]
    fn closing_an_idle_thread_is_harmless() {
        // SAFETY: no preconditions.
        let t = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        close_thread_windows(t);
    }
}
