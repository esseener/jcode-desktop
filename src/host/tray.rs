//! Lightweight zero-dependency Windows system tray integration for the host.
//!
//! The tray icon lives on a tiny dedicated Win32 message thread. Tray clicks
//! are forwarded to GPUI over an async channel; the GPUI side never touches
//! Win32 handles. Dropping [`TrayGuard`] posts `WM_CLOSE` to the tray window
//! and waits briefly for the thread to call `Shell_NotifyIconW(NIM_DELETE)`
//! so no ghost icon is left in the notification area.

use anyhow::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayEvent {
    Show,
    Hide,
    Quit,
}

/// Marker installed in GPUI's global state after the tray icon is registered.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
struct TrayResidency;

impl gpui::Global for TrayResidency {}

/// True on Windows when the tray is resident and the user turned off
/// "关闭窗口时最小化到托盘驻守", so closing the main window must quit.
pub fn close_quits_app(cx: &gpui::App) -> bool {
    cfg!(target_os = "windows")
        && cx.has_global::<TrayResidency>()
        && !jcode_desktop_ui_core::config::close_to_tray_from_disk()
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub struct TrayGuard {
    #[cfg(target_os = "windows")]
    hwnd: isize,
    #[cfg(target_os = "windows")]
    finished: Option<std::sync::mpsc::Receiver<()>>,
    #[cfg(target_os = "windows")]
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(not(target_os = "windows"))]
pub fn install(
    _cx: &mut gpui::App,
    _on_event: impl Fn(TrayEvent, &mut gpui::App) + 'static,
) -> Result<Option<TrayGuard>> {
    Ok(None)
}

#[cfg(target_os = "windows")]
pub fn install(
    cx: &mut gpui::App,
    on_event: impl Fn(TrayEvent, &mut gpui::App) + 'static,
) -> Result<Option<TrayGuard>> {
    windows::install(cx, on_event)
}

#[cfg(target_os = "windows")]
mod windows {
    use std::{
        mem::size_of,
        ptr,
        sync::mpsc::{SyncSender, sync_channel},
        thread,
        time::Duration,
    };

    use anyhow::Result;
    use windows_sys::Win32::Foundation::{
        ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFYICONDATAW_0,
        Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
        DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW,
        GetWindowLongPtrW, HICON, HMENU, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED,
        LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING, MSG, MSGFLT_ALLOW, PostMessageW,
        PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu,
        TranslateMessage, WM_APP, WM_CANCELMODE, WM_CLOSE, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
        WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL, WM_RBUTTONUP, WNDCLASSW,
        WS_EX_TOOLWINDOW, WS_OVERLAPPED,
    };

    use super::{TrayEvent, TrayGuard, TrayResidency};

    const TRAY_ICON_ID: u32 = 1;
    const WM_TRAYICON: u32 = WM_APP + 1;
    const ID_SHOW: u32 = 1001;
    const ID_HIDE: u32 = 1002;
    const ID_QUIT: u32 = 1003;
    const FINISH_TIMEOUT: Duration = Duration::from_millis(500);

    struct TrayWindowState {
        events: async_channel::Sender<TrayEvent>,
        icon_data: NOTIFYICONDATAW,
        taskbar_created_message: u32,
    }

    pub(super) fn install(
        cx: &mut gpui::App,
        on_event: impl Fn(TrayEvent, &mut gpui::App) + 'static,
    ) -> Result<Option<TrayGuard>> {
        if std::env::var_os("JCODE_DESKTOP_NO_TRAY").is_some() {
            return Ok(None);
        }

        let (event_tx, event_rx) = async_channel::unbounded::<TrayEvent>();
        let (ready_tx, ready_rx) = sync_channel::<std::result::Result<isize, String>>(1);
        let (finished_tx, finished_rx) = sync_channel::<()>(1);
        // Initialize the host's locale from the desktop config so tray labels
        // match the language chosen in Settings.
        let _ = jcode_desktop_ui_core::config::get();
        let tooltip: &'static str = if jcode_desktop_i18n::is_zh() {
            "Jcode 桌面端"
        } else {
            "Jcode Desktop"
        };
        let thread = thread::Builder::new()
            .name("jcode-tray".into())
            .spawn(move || run_tray_thread(event_tx, tooltip, ready_tx, finished_tx))
            .map_err(|error| anyhow::anyhow!("spawn jcode-tray thread: {error}"))?;

        let hwnd = match ready_rx.recv() {
            Ok(Ok(hwnd)) => hwnd,
            Ok(Err(message)) => {
                let _ = thread.join();
                anyhow::bail!("register Windows tray icon: {message}");
            }
            Err(_) => {
                let _ = thread.join();
                anyhow::bail!("Windows tray thread exited before registering its icon");
            }
        };

        cx.set_global(TrayResidency);
        cx.spawn(async move |cx| {
            while let Ok(event) = event_rx.recv().await {
                cx.update(|cx| on_event(event, cx));
            }
        })
        .detach();

        Ok(Some(TrayGuard {
            hwnd,
            finished: Some(finished_rx),
            thread: Some(thread),
        }))
    }

    fn run_tray_thread(
        events: async_channel::Sender<TrayEvent>,
        tooltip: &str,
        ready: SyncSender<std::result::Result<isize, String>>,
        finished: SyncSender<()>,
    ) {
        let hwnd = match create_tray_window(events, tooltip) {
            Ok(hwnd) => hwnd,
            Err(message) => {
                let _ = ready.send(Err(message));
                let _ = finished.send(());
                return;
            }
        };
        let _ = ready.send(Ok(hwnd as isize));

        let mut message = MSG {
            hwnd: ptr::null_mut(),
            message: 0,
            wParam: 0,
            lParam: 0,
            time: 0,
            pt: POINT { x: 0, y: 0 },
        };
        loop {
            // SAFETY: `message` is a valid writable MSG owned by this thread.
            let result = unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) };
            if result <= 0 {
                break;
            }
            // SAFETY: GetMessageW filled `message` with a valid message and
            // both calls only borrow it for the duration of the call.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        let _ = finished.send(());
    }

    fn create_tray_window(
        events: async_channel::Sender<TrayEvent>,
        tooltip: &str,
    ) -> std::result::Result<HWND, String> {
        let class_name = wide("JcodeDesktopTrayWindow");
        let window_title = wide("Jcode Desktop Tray");
        let taskbar_created = wide("TaskbarCreated");

        // SAFETY: GetModuleHandleW(NULL) queries this process's module handle
        // and accepts a null module name.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        if hinstance.is_null() {
            return Err(format!(
                "GetModuleHandleW failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // SAFETY: `class_name` is a null-terminated UTF-16 string that outlives
        // the call and every other WNDCLASSW field is valid for the call.
        let atom = unsafe {
            let window_class = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(tray_window_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&window_class)
        };
        if atom == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error().map(|code| code as u32) != Some(ERROR_CLASS_ALREADY_EXISTS) {
                return Err(format!("RegisterClassW failed: {error}"));
            }
        }

        // SAFETY: `taskbar_created` is a null-terminated UTF-16 string that
        // outlives the call; RegisterWindowMessageW only reads it.
        let taskbar_created_message = unsafe { RegisterWindowMessageW(taskbar_created.as_ptr()) };
        if taskbar_created_message == 0 {
            return Err(format!(
                "RegisterWindowMessageW(TaskbarCreated) failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // A hidden top-level tool window receives the TaskbarCreated broadcast
        // that lets the icon re-register after Explorer restarts. Message-only
        // windows (HWND_MESSAGE) never receive broadcast messages.
        // SAFETY: class_name and window_title are null-terminated UTF-16
        // strings that outlive the call; every optional parameter is null.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                window_title.as_ptr(),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        // SAFETY: hwnd is the live window just created on this thread.
        unsafe {
            ChangeWindowMessageFilterEx(
                hwnd,
                taskbar_created_message,
                MSGFLT_ALLOW,
                ptr::null_mut(),
            );
        }

        let icon = load_tray_icon(hinstance);
        let mut icon_data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: icon,
            szTip: [0; 128],
            dwState: 0,
            dwStateMask: 0,
            szInfo: [0; 256],
            Anonymous: NOTIFYICONDATAW_0 { uTimeout: 0 },
            szInfoTitle: [0; 64],
            dwInfoFlags: 0,
            guidItem: windows_sys::core::GUID::from_u128(0),
            hBalloonIcon: ptr::null_mut(),
        };
        copy_wide(&mut icon_data.szTip, tooltip);

        let state = Box::new(TrayWindowState {
            events,
            icon_data,
            taskbar_created_message,
        });
        // SAFETY: state is a unique Box allocation whose ownership moves to
        // the window and is reclaimed by Box::from_raw in tray_window_proc on
        // WM_NCDESTROY.
        let state_ptr = {
            let raw = Box::into_raw(state);
            // SAFETY: hwnd is a live window created above and raw is the Box
            // pointer that WM_NCDESTROY later reclaims through GWLP_USERDATA.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            }
            raw
        };

        // SAFETY: hwnd is the live window created above and state_ptr points to
        // the state stored on GWLP_USERDATA; Shell_NotifyIconW only reads it.
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, ptr::addr_of!((*state_ptr).icon_data)) };
        if added == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: hwnd is the live window; DestroyWindow synchronously
            // delivers WM_NCDESTROY, which frees state_ptr.
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(format!("Shell_NotifyIconW(NIM_ADD) failed: {error}"));
        }
        Ok(hwnd)
    }

    fn load_tray_icon(hinstance: HINSTANCE) -> HICON {
        // Resource ID 1 is the RT_GROUP_ICON embedded by build.rs and
        // packaging/windows/jcode-desktop.rc.
        // SAFETY: hinstance is this process's module handle, integer resource
        // ID 1 is the MAKEINTRESOURCEW form LoadImageW expects, and LR_SHARED
        // returns a system-owned icon.
        let mut icon: HICON = unsafe {
            LoadImageW(
                hinstance,
                1usize as *const u16,
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            )
        };
        if icon.is_null() {
            // SAFETY: IDI_APPLICATION is a predefined system icon resource and
            // a null hInstance selects the shared system resource pool.
            icon = unsafe { LoadIconW(ptr::null_mut(), IDI_APPLICATION) };
        }
        icon
    }

    // SAFETY: Windows calls this on the tray thread with a valid HWND; the
    // procedure only touches state stored on GWLP_USERDATA for that window.
    unsafe extern "system" fn tray_window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NCDESTROY {
            // SAFETY: WM_NCDESTROY is delivered once for the window; the stored
            // pointer came from Box::into_raw and is reclaimed exactly here.
            let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
            if raw != 0 {
                // SAFETY: clear GWLP_USERDATA before dropping and reconstruct
                // the Box from the pointer created by Box::into_raw.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(raw as *mut TrayWindowState));
                }
            }
            // SAFETY: DefWindowProcW accepts any valid window handle.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }

        // SAFETY: GWLP_USERDATA stores null during creation and otherwise the
        // live Box<TrayWindowState> pointer installed by create_tray_window.
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayWindowState;
        if state_ptr.is_null() {
            // SAFETY: DefWindowProcW accepts any valid window handle.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }

        match message {
            WM_TRAYICON => {
                match lparam as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                        // SAFETY: state_ptr is the live state owned by this
                        // window until WM_NCDESTROY.
                        let state = unsafe { &*state_ptr };
                        let _ = state.events.try_send(TrayEvent::Show);
                    }
                    WM_RBUTTONUP | WM_CONTEXTMENU => show_tray_menu(hwnd),
                    _ => {}
                }
                0
            }
            WM_COMMAND => {
                let command = (wparam & 0xffff) as u32;
                let event = match command {
                    ID_SHOW => Some(TrayEvent::Show),
                    ID_HIDE => Some(TrayEvent::Hide),
                    ID_QUIT => Some(TrayEvent::Quit),
                    _ => None,
                };
                if let Some(event) = event {
                    // SAFETY: state_ptr is the live state owned by this window.
                    let state = unsafe { &*state_ptr };
                    let _ = state.events.try_send(event);
                }
                0
            }
            WM_CLOSE => {
                // SAFETY: state_ptr points to the live state owned by this
                // window; the pointer stays valid until WM_NCDESTROY, which
                // runs inside DestroyWindow below.
                unsafe {
                    let _ = Shell_NotifyIconW(NIM_DELETE, ptr::addr_of!((*state_ptr).icon_data));
                }
                // SAFETY: hwnd is this live window; DestroyWindow delivers
                // WM_DESTROY and WM_NCDESTROY synchronously on this thread.
                unsafe {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                // SAFETY: PostQuitMessage only posts WM_QUIT to this thread.
                unsafe {
                    PostQuitMessage(0);
                }
                0
            }
            _ => {
                // SAFETY: state_ptr is the live state owned by this window.
                let state = unsafe { &*state_ptr };
                if message != 0 && message == state.taskbar_created_message {
                    // Explorer restarted and dropped our icon; re-add it.
                    // SAFETY: Shell_NotifyIconW only reads icon_data, which is
                    // part of the live state owned by this window.
                    unsafe {
                        let _ = Shell_NotifyIconW(NIM_ADD, ptr::addr_of!((*state_ptr).icon_data));
                    }
                    return 0;
                }
                // SAFETY: DefWindowProcW accepts any valid window handle.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
    }

    fn show_tray_menu(hwnd: HWND) {
        // SAFETY: CreatePopupMenu takes no arguments and returns a new menu
        // handle owned by this thread, or null on failure.
        let menu: HMENU = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let (show_text, hide_text, quit_text) = if jcode_desktop_i18n::is_zh() {
            ("显示主窗口", "隐藏到托盘", "退出 Jcode")
        } else {
            ("Show Jcode", "Hide to Tray", "Quit Jcode")
        };
        let show_label = wide(show_text);
        let hide_label = wide(hide_text);
        let quit_label = wide(quit_text);
        // SAFETY: `menu` is a valid popup menu created above and AppendMenuW
        // copies the null-terminated label strings during each call.
        unsafe {
            AppendMenuW(menu, MF_STRING, ID_SHOW as usize, show_label.as_ptr());
            AppendMenuW(menu, MF_STRING, ID_HIDE as usize, hide_label.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(menu, MF_STRING, ID_QUIT as usize, quit_label.as_ptr());
        }

        let mut point = POINT { x: 0, y: 0 };
        // SAFETY: `point` is a valid writable POINT for the duration of the call.
        let has_cursor = unsafe { GetCursorPos(&mut point) } != 0;

        // SAFETY: `menu` and `hwnd` are valid handles for the duration of the
        // calls; TrackPopupMenu may dispatch WM_COMMAND synchronously to our
        // own window procedure, which looks up the state via GWLP_USERDATA.
        unsafe {
            SetForegroundWindow(hwnd);
            if has_cursor {
                TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                    point.x,
                    point.y,
                    0,
                    hwnd,
                    ptr::null(),
                );
            }
            PostMessageW(hwnd, WM_NULL, 0, 0);
            DestroyMenu(menu);
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn copy_wide(destination: &mut [u16], text: &str) {
        destination.fill(0);
        let capacity = destination.len().saturating_sub(1);
        let mut encoded = text.encode_utf16();
        for slot in destination.iter_mut().take(capacity) {
            match encoded.next() {
                Some(unit) => *slot = unit,
                None => break,
            }
        }
    }

    impl Drop for TrayGuard {
        fn drop(&mut self) {
            let hwnd = self.hwnd as HWND;
            // SAFETY: `hwnd` was returned by CreateWindowExW on the tray
            // thread and stays valid until that thread processes WM_CLOSE.
            unsafe {
                PostMessageW(hwnd, WM_CANCELMODE, 0, 0);
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            let finished = match self.finished.take() {
                Some(finished) => finished.recv_timeout(FINISH_TIMEOUT).is_ok(),
                None => false,
            };
            if finished {
                if let Some(thread) = self.thread.take() {
                    let _ = thread.join();
                }
            } else {
                // A nested popup-menu loop did not drain in time. Detach
                // instead of blocking application shutdown indefinitely.
                let _ = self.thread.take();
            }
        }
    }
}
