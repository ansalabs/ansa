//! Checked operations used by the command catalog and the window picker.

use super::*;
use crate::focus::{native as focus, FocusTarget};
use windows::Win32::Graphics::Dwm::DWMWA_EXTENDED_FRAME_BOUNDS;
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, PostMessageW, SetWindowPlacement, ShowWindowAsync, GWL_STYLE,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWNORMAL,
    WINDOWPLACEMENT, WM_CLOSE, WPF_ASYNCWINDOWPLACEMENT, WS_EX_TOPMOST, WS_THICKFRAME,
};

/// Keeps all geometry calls on this worker in physical desktop pixels.
#[derive(Debug)]
pub struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    pub fn enter() -> Result<Self, NativeWindowError> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if previous.is_invalid() {
            return Err(NativeWindowError::Platform {
                reason: "Could not establish physical display coordinates".into(),
            });
        }
        Ok(Self(previous))
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

pub fn capture(id: u64, expected_pid: u32) -> Option<FocusTarget> {
    let hwnd = live_window(id).ok()?;
    let target = focus::capture_window(hwnd.0, None, true)?;
    (target.data.pid == expected_pid && checked(&target).is_ok()).then_some(target)
}

pub fn id(target: &FocusTarget) -> u64 {
    target.data.hwnd as usize as u64
}

pub fn icon_source(target: &FocusTarget) -> Option<String> {
    checked(target).ok()?;
    process_image_path(target.data.pid)
}

pub fn same_window(a: &FocusTarget, b: &FocusTarget) -> bool {
    a.data.hwnd == b.data.hwnd
        && a.data.pid == b.data.pid
        && a.data.thread_id == b.data.thread_id
        && a.data.creation_time == b.data.creation_time
}

fn checked(target: &FocusTarget) -> Result<HWND, NativeWindowError> {
    let hwnd = live_window(id(target))?;
    if focus::verify_window(target, 0, true).is_err()
        || unsafe {
            hwnd == GetShellWindow()
                || is_cloaked(hwnd)
                || GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
                || GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid())
                || window_title(hwnd).is_empty()
        }
    {
        return Err(NativeWindowError::NotFound { id: id(target) });
    }
    Ok(hwnd)
}

pub fn validate(target: &FocusTarget) -> Result<(), NativeWindowError> {
    checked(target).map(|_| ())
}

/// Issues a non-blocking activation request while the caller still owns focus.
pub fn request_focus(target: &FocusTarget) -> Result<(), NativeWindowError> {
    let hwnd = checked(target)?;
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Placement {
    native: WINDOWPLACEMENT,
    pub monitor: NativeBounds,
    pub work: NativeBounds,
    pub frame: NativeBounds,
    pub display: usize,
    pub state: NativeWindowState,
    dpi: u32,
}

pub fn placement(target: &FocusTarget) -> Result<Placement, NativeWindowError> {
    let hwnd = checked(target)?;
    let mut native = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut native) }.map_err(|_| NativeWindowError::Platform {
        reason: "Could not read the window's placement".into(),
    })?;
    let monitors = enumerate_monitors();
    let display = display_index_for_window(id(target), &monitors).ok_or_else(|| {
        NativeWindowError::Platform {
            reason: "Display unavailable".into(),
        }
    })? as usize;
    let monitor = monitors[display];
    let outer = outer_rect(hwnd)?;
    let frame = frame_rect(hwnd, outer);
    let state = observed_state(id(target), rect_bounds(frame), &monitors);
    // WINDOWPLACEMENT uses workspace coordinates for these non-tool windows.
    let frame = if state == NativeWindowState::Minimized {
        let rect = native.rcNormalPosition;
        let mut bounds = rect_bounds(rect);
        bounds.x += monitor.work.x - monitor.monitor.x;
        bounds.y += monitor.work.y - monitor.monitor.y;
        bounds
    } else {
        rect_bounds(frame)
    };
    Ok(Placement {
        native,
        monitor: monitor.monitor,
        work: monitor.work,
        frame,
        display,
        state,
        dpi: unsafe { GetDpiForWindow(hwnd) },
    })
}

pub fn restore_previous(
    target: &FocusTarget,
    previous: &Placement,
) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = checked(target)?;
    if !enumerate_monitors()
        .iter()
        .any(|monitor| monitor.monitor == previous.monitor && monitor.work == previous.work)
    {
        return Ok(denied("The original display work area has changed"));
    }
    let mut restore = previous.native;
    restore.flags |= WPF_ASYNCWINDOWPLACEMENT;
    if unsafe { SetWindowPlacement(hwnd, &restore) }.is_err() {
        return Ok(denied("Windows refused to restore the previous placement"));
    }
    verify_until("Windows did not restore the previous placement", || {
        placement(target).is_ok_and(|current| {
            current.state == previous.state
                && current.dpi == previous.dpi
                && bounds_match(
                    rect_bounds(current.native.rcNormalPosition),
                    rect_bounds(previous.native.rcNormalPosition),
                )
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateAction {
    Focus,
    Minimize,
    Maximize,
    Restore,
    ToggleMaximize,
    ToggleTopmost,
    Close,
}

pub fn state(
    target: &FocusTarget,
    action: StateAction,
) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = checked(target)?;
    if action == StateAction::Close {
        return Ok(
            if unsafe { PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default()) }
                .is_ok()
            {
                NativeWindowOutcome::Unverified {
                    reason: "Close requested; the app may ask you to save".into(),
                }
            } else {
                denied("Windows refused the close request")
            },
        );
    }
    if action == StateAction::ToggleTopmost {
        let topmost =
            || unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 };
        let enabled = !topmost();
        let order = if enabled {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        if unsafe {
            SetWindowPos(
                hwnd,
                Some(order),
                0,
                0,
                0,
                0,
                SWP_ASYNCWINDOWPOS | SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            )
        }
        .is_err()
        {
            return Ok(denied("Windows refused to change Always on Top"));
        }
        return verify_until("Could not verify Always on Top", || {
            checked(target).is_ok() && topmost() == enabled
        });
    }
    let is_minimized = || unsafe { IsIconic(hwnd).as_bool() };
    let is_maximized = || unsafe { IsZoomed(hwnd).as_bool() };
    let show = match action {
        StateAction::Focus if !is_minimized() => None,
        StateAction::Focus => Some(SW_RESTORE),
        StateAction::Minimize => Some(SW_MINIMIZE),
        StateAction::Maximize => Some(SW_MAXIMIZE),
        StateAction::ToggleMaximize if !is_maximized() => Some(SW_MAXIMIZE),
        _ => Some(SW_SHOWNORMAL),
    };
    if let Some(show) = show {
        let _ = unsafe { ShowWindowAsync(hwnd, show) };
        let result = verify_until("The app did not enter the requested window state", || {
            checked(target).is_ok()
                && match show {
                    SW_MINIMIZE => is_minimized(),
                    SW_MAXIMIZE => is_maximized() && !is_minimized(),
                    _ => !is_minimized() && (action == StateAction::Focus || !is_maximized()),
                }
        })?;
        if result != NativeWindowOutcome::Applied {
            return Ok(result);
        }
    }
    if action == StateAction::Focus {
        let hwnd = checked(target)?;
        let _ = unsafe { SetForegroundWindow(hwnd) };
        return verify_until("Windows did not grant foreground activation", || {
            checked(target).is_ok() && is_same_window(unsafe { GetForegroundWindow() }, id(target))
        });
    }
    Ok(NativeWindowOutcome::Applied)
}

pub fn set_frame(
    target: &FocusTarget,
    bounds: NativeBounds,
    resize: bool,
) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = checked(target)?;
    if resize && unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_THICKFRAME.0 == 0 } {
        return Ok(denied("This window does not support resizing"));
    }
    if resize && !(1..=MAX_DIMENSION).contains(&bounds.width)
        || resize && !(1..=MAX_DIMENSION).contains(&bounds.height)
    {
        return Ok(denied("Requested window dimensions are out of range"));
    }
    if unsafe { IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() } {
        let result = state(target, StateAction::Restore)?;
        if result != NativeWindowOutcome::Applied {
            return Ok(result);
        }
    }
    let hwnd = checked(target)?;
    let outer = outer_rect(hwnd)?;
    let frame = frame_rect(hwnd, outer);
    let requested = if resize {
        bounds
    } else {
        let current = rect_bounds(frame);
        NativeBounds::new(bounds.x, bounds.y, current.width, current.height)
    };
    let left = frame.left - outer.left;
    let top = frame.top - outer.top;
    let width = bounds.width as i32 + left + outer.right - frame.right;
    let height = bounds.height as i32 + top + outer.bottom - frame.bottom;
    let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    if !resize {
        flags |= SWP_NOSIZE;
    }
    if unsafe {
        SetWindowPos(
            hwnd,
            None,
            bounds.x - left,
            bounds.y - top,
            width,
            height,
            flags,
        )
    }
    .is_err()
    {
        return Ok(denied(
            "Windows refused the move or resize; the app may be elevated",
        ));
    }
    verify_until(
        "The app adjusted or rejected the requested window bounds",
        || {
            checked(target).is_ok()
                && outer_rect(hwnd).is_ok_and(|outer| {
                    let actual = rect_bounds(frame_rect(hwnd, outer));
                    bounds_match(actual, requested)
                })
        },
    )
}

fn outer_rect(hwnd: HWND) -> Result<RECT, NativeWindowError> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.map_err(|_| NativeWindowError::Platform {
        reason: "Could not read the window bounds".into(),
    })?;
    Ok(rect)
}

fn frame_rect(hwnd: HWND, outer: RECT) -> RECT {
    let mut frame = RECT::default();
    if unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .is_ok()
        && frame.right > frame.left
        && frame.bottom > frame.top
    {
        frame
    } else {
        outer
    }
}

fn rect_bounds(rect: RECT) -> NativeBounds {
    NativeBounds::new(
        rect.left,
        rect.top,
        (rect.right - rect.left).max(0) as u32,
        (rect.bottom - rect.top).max(0) as u32,
    )
}

fn denied(reason: &str) -> NativeWindowOutcome {
    NativeWindowOutcome::Denied {
        reason: reason.into(),
    }
}

fn verify_until(
    reason: &str,
    observed: impl Fn() -> bool,
) -> Result<NativeWindowOutcome, NativeWindowError> {
    for _ in 0..12 {
        if observed() {
            return Ok(NativeWindowOutcome::Applied);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(NativeWindowOutcome::Unverified {
        reason: reason.into(),
    })
}
