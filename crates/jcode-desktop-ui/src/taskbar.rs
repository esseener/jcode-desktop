//! Taskbar running indicator (Windows indeterminate progress bar).
//!
//! Panels report their own busy state as they render, and the workspace
//! reports daemon activity plus the set of open panels. Any busy panel or
//! running daemon session makes the app's taskbar button show the standard
//! running marquee; clearing both removes it.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use gpui::{EntityId, Window};
use jcode_desktop_sys::TaskbarProgress;

#[derive(Default)]
struct State {
    hwnd: isize,
    busy_panels: HashSet<EntityId>,
    daemon_busy: bool,
    applied: Option<(isize, bool)>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn window_hwnd(window: &Window) -> isize {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::RawWindowHandle;

        if let Ok(handle) = raw_window_handle::HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            return handle.hwnd.get() as isize;
        }
    }
    let _ = window;
    0
}

fn update(window: &Window, mutate: impl FnOnce(&mut State)) {
    let hwnd = window_hwnd(window);
    let mut state = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    mutate(&mut state);
    if hwnd != 0 {
        state.hwnd = hwnd;
    }
    let busy = state.daemon_busy || !state.busy_panels.is_empty();
    if state.hwnd == 0 {
        return;
    }
    if let Some((old_hwnd, old_busy)) = state.applied
        && old_hwnd != state.hwnd
        && old_busy
    {
        jcode_desktop_sys::set_taskbar_progress(old_hwnd, TaskbarProgress::None);
    }
    let desired = (state.hwnd, busy);
    if state.applied == Some(desired) {
        return;
    }
    jcode_desktop_sys::set_taskbar_progress(
        state.hwnd,
        if busy {
            TaskbarProgress::Indeterminate
        } else {
            TaskbarProgress::None
        },
    );
    state.applied = Some(desired);
}

/// Report whether one panel is currently processing a turn.
pub(crate) fn set_panel_busy(window: &Window, panel: EntityId, busy: bool) {
    update(window, |state| {
        if busy {
            state.busy_panels.insert(panel);
        } else {
            state.busy_panels.remove(&panel);
        }
    });
}

/// Sync daemon activity and forget panels that are no longer open.
pub(crate) fn sync_workspace(window: &Window, daemon_busy: bool, open_panels: &[EntityId]) {
    update(window, |state| {
        state.daemon_busy = daemon_busy;
        state.busy_panels.retain(|panel| open_panels.contains(panel));
    });
}
