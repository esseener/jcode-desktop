//! Windows taskbar integration.
//!
//! The desktop host uses `ITaskbarList3::SetProgressState` to paint the
//! indeterminate marquee under the app's taskbar button while any session is
//! running, matching the "working" indicator users expect from other agents.
//! The COM interface is resolved lazily on the UI thread and cached there.

use super::TaskbarProgress;
use core::cell::Cell;
use core::ffi::c_void;
use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};

const CLSID_TASKBAR_LIST: GUID = GUID::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
const IID_ITASKBAR_LIST3: GUID = GUID::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);

const TBPF_NOPROGRESS: i32 = 0;
const TBPF_INDETERMINATE: i32 = 1;

/// Vtable prefix shared by `ITaskbarList`, `ITaskbarList2`, and
/// `ITaskbarList3`. Only the entries up to `SetProgressState` are called;
/// the later `ITaskbarList3` methods are not needed.
#[allow(dead_code)]
#[repr(C)]
struct ITaskbarList3Vtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    hr_init: unsafe extern "system" fn(*mut c_void) -> i32,
    add_tab: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    delete_tab: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    activate_tab: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    set_active_alt: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    mark_fullscreen_window: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> i32,
    set_progress_value: unsafe extern "system" fn(*mut c_void, *mut c_void, u64, u64) -> i32,
    set_progress_state: unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> i32,
}

thread_local! {
    /// Lazily created `ITaskbarList3` for this UI thread; null until needed.
    static TASKBAR_LIST: Cell<*mut c_void> = const { Cell::new(core::ptr::null_mut()) };
}

fn taskbar_list() -> Option<*mut c_void> {
    TASKBAR_LIST.with(|slot| {
        let existing = slot.get();
        if !existing.is_null() {
            return Some(existing);
        }
        // SAFETY: CoInitializeEx accepts a null reserved pointer. It may
        // return S_FALSE when COM is already initialized or an error when the
        // thread already picked another apartment model; either way
        // CoCreateInstance below determines whether the shell object is usable.
        unsafe {
            CoInitializeEx(core::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        }
        let mut list: *mut c_void = core::ptr::null_mut();
        // SAFETY: both GUIDs are initialized constants, `list` is a valid
        // out-pointer, and a null outer unknown requests a fresh in-process
        // TaskbarList object.
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_TASKBAR_LIST,
                core::ptr::null_mut(),
                CLSCTX_ALL,
                &IID_ITASKBAR_LIST3,
                &mut list,
            )
        };
        if hr < 0 || list.is_null() {
            return None;
        }
        // SAFETY: the successful CoCreateInstance call returned a live COM
        // pointer whose first word is the ITaskbarList3 vtable.
        let vtable = unsafe { *(list as *const *const ITaskbarList3Vtbl) };
        // SAFETY: `hr_init` is the `ITaskbarList::HrInit` slot in the
        // `ITaskbarList3` vtable and must run once before other methods.
        let init = unsafe { ((*vtable).hr_init)(list) };
        if init < 0 {
            // SAFETY: `list` is a live COM pointer; releasing it balances the
            // reference acquired by CoCreateInstance.
            unsafe {
                ((*vtable).release)(list);
            }
            return None;
        }
        slot.set(list);
        Some(list)
    })
}

/// Drive the taskbar button's progress state for `hwnd`.
///
/// Call from the UI thread with a live top-level window handle. Failures are
/// silently ignored: some shells disable the taskbar button API (for example
/// under remote sessions), and that must never affect the app.
pub fn set_taskbar_progress(hwnd: isize, progress: TaskbarProgress) {
    if hwnd == 0 {
        return;
    }
    let Some(list) = taskbar_list() else {
        return;
    };
    let flag = match progress {
        TaskbarProgress::None => TBPF_NOPROGRESS,
        TaskbarProgress::Indeterminate => TBPF_INDETERMINATE,
    };
    // SAFETY: `list` is the live ITaskbarList3 created above and `hwnd` is a
    // caller-supplied top-level window handle borrowed for the duration of
    // the call.
    let vtable = unsafe { *(list as *const *const ITaskbarList3Vtbl) };
    // SAFETY: `set_progress_state` is the ITaskbarList3::SetProgressState slot
    // in the live vtable; the HWND is passed through as the shell expects.
    unsafe {
        ((*vtable).set_progress_state)(list, hwnd as *mut c_void, flag);
    }
}
