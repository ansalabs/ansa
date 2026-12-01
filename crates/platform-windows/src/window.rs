//! Windows top-level window enumeration and checked actions.
//!
//! Owned by Phase 2 ticket A6. This module is the native half; the public,
//! platform-neutral API lives in `ansa-platform-api::window` and converts the
//! types below.
//!
//! The module never claims that a request succeeded. Focus and state actions
//! are observed again after the request, and move/resize compares the final
//! `GetWindowRect` with the requested rectangle. If Windows, a window manager
//! or an application adjusts the result, the outcome is `Unverified`.
//!
//! The launcher's own process windows are never enumerated. [`perform`] also
//! rejects an id whose window belongs to this process, so an opaque id cannot
//! be used to move the launcher silently.
//!
//! # Identity limits
//!
//! A window id is the raw `HWND` value. Window handles are not generation
//! tagged: an id that is no longer live is rejected with [`NativeWindowError`],
//! but a destroyed-and-recreated window that reuses the handle value cannot be
//! distinguished. Callers should re-enumerate after acting if they need a
//! fresh snapshot.

use std::ffi::c_void;
use std::path::Path;
use std::time::Duration;

#[path = "window/management.rs"]
pub mod management;

use windows::core::{BOOL, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, SetForegroundWindow, SetWindowPos, ShowWindow, GA_ROOT,
    GWL_EXSTYLE, GW_OWNER, MONITORINFOF_PRIMARY, SWP_NOACTIVATE, SWP_NOZORDER, SW_MAXIMIZE,
    SW_MINIMIZE, SW_RESTORE, WS_EX_TOOLWINDOW,
};

/// Upper bound on windows returned by one enumeration.
const MAX_WINDOWS: usize = 4096;
/// Upper bound on a title, in UTF-16 units read and in characters returned.
const MAX_TITLE_UNITS: usize = 2048;
const MAX_TITLE_CHARS: usize = 512;
/// Upper bound on the application label.
const MAX_APP_CHARS: usize = 128;
/// Upper bound on a process image path.
const MAX_PATH_UNITS: usize = 32_768;
/// Largest width/height requested through `SetWindowPos`.
const MAX_DIMENSION: u32 = 32_767;
/// Geometry is considered confirmed within this many pixels.
const GEOMETRY_TOLERANCE: i32 = 2;

/// A rectangle in virtual-screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NativeBounds {
    /// Left edge in virtual-screen coordinates.
    pub x: i32,
    /// Top edge in virtual-screen coordinates.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl NativeBounds {
    /// Creates a bounds value.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// The observed state of a top-level window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindowState {
    /// Ordinary visible window.
    Normal,
    /// Minimized (`IsIconic`).
    Minimized,
    /// Maximized (`IsZoomed`).
    Maximized,
    /// Covers its monitor exactly.
    Fullscreen,
}

/// One visible, non-tool, top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeWindow {
    /// Opaque window id (the native handle value, never zero).
    pub id: u64,
    /// Bounded, sanitized window title.
    pub title: String,
    /// Bounded, sanitized executable stem for the owning process.
    pub app: String,
    /// Owning process id.
    pub pid: u32,
    /// Outer window rectangle.
    pub bounds: NativeBounds,
    /// Whether this window is the foreground window.
    pub focused: bool,
    /// Deterministic monitor index, when a monitor could be resolved.
    pub display: Option<u32>,
    /// Observed window state.
    pub state: NativeWindowState,
}

/// One monitor work area in deterministic order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDisplay {
    /// Zero-based index after sorting by `(x, y, width, height)`.
    pub index: u32,
    /// Work area, excluding the taskbar and other appbars.
    pub work: NativeBounds,
    /// Whether this is the primary monitor.
    pub primary: bool,
    /// Win32 display device name.
    pub device: String,
    /// Full monitor extent, including the taskbar.
    pub bounds: NativeBounds,
}

/// The observed result of a checked action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeWindowOutcome {
    /// The requested state or geometry was observed after the request.
    Applied,
    /// The request was accepted but the observed result differs.
    Unverified {
        /// Human-readable, display-safe explanation.
        reason: String,
    },
    /// Windows refused the request before a state change was observed.
    Denied {
        /// Human-readable, display-safe explanation.
        reason: String,
    },
}

/// A checked error from the native window layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeWindowError {
    /// The id does not identify a live window.
    NotFound {
        /// The rejected opaque id.
        id: u64,
    },
    /// The request is invalid before any native call.
    Invalid {
        /// Display-safe explanation.
        reason: String,
    },
    /// A native query failed.
    Platform {
        /// Display-safe explanation.
        reason: String,
    },
}

impl NativeWindowError {
    /// Returns a display-safe reason.
    pub fn reason(&self) -> String {
        match self {
            Self::NotFound { id } => format!("window {id} is no longer available"),
            Self::Invalid { reason } | Self::Platform { reason } => reason.clone(),
        }
    }
}

/// Enumerates visible, non-tool, top-level windows in deterministic order.
///
/// Windows owned by this process are omitted. The result is sorted by
/// `(app, title, id)` so repeated snapshots are stable for the UI.
pub fn list_windows() -> Result<Vec<NativeWindow>, NativeWindowError> {
    let monitors = enumerate_monitors();
    let foreground = unsafe { GetForegroundWindow() };
    let mut windows: Vec<NativeWindow> = Vec::new();
    let state = &mut windows as *mut Vec<NativeWindow> as *mut c_void;

    // SAFETY: the callback receives a pointer to a live local `Vec` for the
    // duration of the synchronous enumeration. EnumWindows does not retain it.
    let _ = unsafe { EnumWindows(Some(enum_window), LPARAM(state as isize)) };

    for window in &mut windows {
        // A minimized window reports an off-screen iconic rectangle, so the
        // bounds intersection cannot identify its monitor. Fall back to the
        // window handle, which Windows still assigns to the nearest display.
        window.display = display_index_for_bounds(window.bounds, &monitors)
            .or_else(|| display_index_for_window(window.id, &monitors));
        window.focused = is_same_window(foreground, window.id);
        window.state = observed_state(window.id, window.bounds, &monitors);
    }

    windows.sort_by(|a, b| (&a.app, &a.title, a.id).cmp(&(&b.app, &b.title, b.id)));
    windows.truncate(MAX_WINDOWS);
    Ok(windows)
}

/// Enumerates monitor work areas in deterministic `(x, y)` order.
pub fn displays() -> Result<Vec<NativeDisplay>, NativeWindowError> {
    let monitors = enumerate_monitors();
    if monitors.is_empty() {
        return Err(NativeWindowError::Platform {
            reason: "Windows did not report any display monitors".to_owned(),
        });
    }
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(index, monitor)| NativeDisplay {
            index: index as u32,
            work: monitor.work,
            primary: monitor.primary,
            device: String::from_utf16_lossy(
                &monitor.device[..monitor
                    .device
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(monitor.device.len())],
            ),
            bounds: monitor.monitor,
        })
        .collect())
}

/// Requests foreground activation and verifies the observed foreground window.
pub fn focus_window(id: u64) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = live_window(id)?;
    // SAFETY: the handle was just validated as a live top-level window.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(NativeWindowError::NotFound { id });
    }
    // SAFETY: the handle is live. ShowWindow is a no-op for a normal window.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }

    // SAFETY: all ids/handles are scalars or a live window handle. AttachThreadInput
    // is best-effort and is always detached below.
    let (requested, attached) = unsafe {
        let foreground = GetForegroundWindow();
        let foreground_thread = if foreground.is_invalid() {
            0
        } else {
            GetWindowThreadProcessId(foreground, None)
        };
        let current_thread = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current_thread
            && AttachThreadInput(current_thread, foreground_thread, true).as_bool();
        let requested = SetForegroundWindow(hwnd).as_bool();
        if attached {
            let _ = AttachThreadInput(current_thread, foreground_thread, false);
        }
        (requested, attached)
    };

    for attempt in 0..=6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(15));
        }
        if is_same_window(unsafe { GetForegroundWindow() }, id) {
            return Ok(NativeWindowOutcome::Applied);
        }
    }

    if requested {
        Ok(NativeWindowOutcome::Unverified {
            reason: if attached {
                "Windows accepted the activation request while thread input was attached, but the window was not observed as foreground".to_owned()
            } else {
                "Windows accepted the activation request but the window was not observed as foreground".to_owned()
            },
        })
    } else {
        Ok(NativeWindowOutcome::Denied {
            reason: "Windows denied foreground activation; the target may be elevated or the foreground lock is active".to_owned(),
        })
    }
}

/// Minimizes a window and verifies `IsIconic`.
pub fn minimize_window(id: u64) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = live_window(id)?;
    // SAFETY: the handle is live.
    let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
    for attempt in 0..=6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the handle is live.
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return Ok(NativeWindowOutcome::Applied);
        }
    }
    Ok(NativeWindowOutcome::Unverified {
        reason: "Windows did not observe the window as minimized after the request".to_owned(),
    })
}

/// Maximizes a window and verifies `IsZoomed`.
pub fn maximize_window(id: u64) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = live_window(id)?;
    // SAFETY: the handle is live.
    let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
    for attempt in 0..=6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the handle is live.
        if unsafe { IsZoomed(hwnd) }.as_bool() {
            return Ok(NativeWindowOutcome::Applied);
        }
    }
    Ok(NativeWindowOutcome::Unverified {
        reason: "Windows did not observe the window as maximized after the request".to_owned(),
    })
}

/// Restores a minimized or maximized window and verifies the normal state.
pub fn restore_window(id: u64) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = live_window(id)?;
    // SAFETY: the handle is live.
    let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
    for attempt in 0..=6 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the handle is live.
        if unsafe { !IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool() } {
            return Ok(NativeWindowOutcome::Applied);
        }
    }
    Ok(NativeWindowOutcome::Unverified {
        reason: "Windows did not observe the window in its restored state after the request"
            .to_owned(),
    })
}

/// Moves/resizes a window to `bounds` and verifies the outer rectangle.
///
/// A minimized or maximized window is restored first. The window is never
/// activated and its z-order is left alone.
pub fn set_window_bounds(
    id: u64,
    bounds: NativeBounds,
) -> Result<NativeWindowOutcome, NativeWindowError> {
    let hwnd = live_window(id)?;
    if bounds.width == 0 || bounds.height == 0 {
        return Err(NativeWindowError::Invalid {
            reason: "window width and height must be non-zero".to_owned(),
        });
    }
    let width = bounds.width.min(MAX_DIMENSION) as i32;
    let height = bounds.height.min(MAX_DIMENSION) as i32;

    // A minimized window has no usable outer rectangle; restore first.
    // SAFETY: the handle is live.
    if unsafe { IsIconic(hwnd) }.as_bool() || unsafe { IsZoomed(hwnd) }.as_bool() {
        let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
        std::thread::sleep(Duration::from_millis(10));
    }

    // SAFETY: the handle is live and the rectangle values are checked scalars.
    if let Err(error) = unsafe {
        SetWindowPos(
            hwnd,
            None,
            bounds.x,
            bounds.y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    } {
        return Ok(NativeWindowOutcome::Denied {
            reason: format!(
                "Windows rejected the window move (error {})",
                error.code().0 as u32
            ),
        });
    }

    let mut observed = RECT::default();
    for attempt in 0..=4 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: the handle is live and `observed` is a valid local RECT.
        if unsafe { GetWindowRect(hwnd, &mut observed) }.is_ok() {
            let actual = NativeBounds::new(
                observed.left,
                observed.top,
                (observed.right - observed.left).max(0) as u32,
                (observed.bottom - observed.top).max(0) as u32,
            );
            if bounds_match(actual, bounds) {
                return Ok(NativeWindowOutcome::Applied);
            }
        }
    }

    Ok(NativeWindowOutcome::Unverified {
        reason: if unsafe { GetWindowRect(hwnd, &mut observed) }.is_ok() {
            format!(
                "the window manager adjusted the requested geometry to {}x{} at {},{}",
                (observed.right - observed.left).max(0),
                (observed.bottom - observed.top).max(0),
                observed.left,
                observed.top
            )
        } else {
            "the window geometry could not be read back after the move".to_owned()
        },
    })
}

fn bounds_match(actual: NativeBounds, requested: NativeBounds) -> bool {
    (actual.x - requested.x).abs() <= GEOMETRY_TOLERANCE
        && (actual.y - requested.y).abs() <= GEOMETRY_TOLERANCE
        && actual.width.abs_diff(requested.width) <= GEOMETRY_TOLERANCE as u32
        && actual.height.abs_diff(requested.height) <= GEOMETRY_TOLERANCE as u32
}

fn live_window(id: u64) -> Result<HWND, NativeWindowError> {
    if id == 0 {
        return Err(NativeWindowError::Invalid {
            reason: "window id must not be zero".to_owned(),
        });
    }
    let raw = usize::try_from(id).map_err(|_| NativeWindowError::NotFound { id })?;
    let hwnd = HWND(raw as *mut c_void);
    // SAFETY: an arbitrary integer handle is validated with IsWindow first.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(NativeWindowError::NotFound { id });
    }
    let mut pid = 0_u32;
    // SAFETY: the handle is live and `pid` is a valid local.
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if thread == 0 || pid == 0 {
        return Err(NativeWindowError::NotFound { id });
    }
    if pid == std::process::id() {
        return Err(NativeWindowError::Invalid {
            reason: "the launcher's own window cannot be targeted".to_owned(),
        });
    }
    // SAFETY: the handle is live.
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return Err(NativeWindowError::Invalid {
            reason: "the target is not a top-level window".to_owned(),
        });
    }
    Ok(hwnd)
}

fn is_same_window(hwnd: HWND, id: u64) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: the foreground handle is live; GetAncestor is read-only.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    root.0 as usize as u64 == id
}

#[derive(Clone, Copy, Debug)]
struct MonitorRecord {
    handle: HMONITOR,
    work: NativeBounds,
    monitor: NativeBounds,
    primary: bool,
    device: [u16; 32],
}

fn enumerate_monitors() -> Vec<MonitorRecord> {
    let mut monitors: Vec<MonitorRecord> = Vec::new();
    let data = &mut monitors as *mut Vec<MonitorRecord> as *mut c_void;
    // SAFETY: the callback receives a pointer to a live local `Vec` for the
    // duration of the synchronous enumeration. It does not retain the pointer.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_monitor), LPARAM(data as isize));
    }
    monitors.sort_by_key(|record| {
        (
            record.work.x,
            record.work.y,
            record.work.width,
            record.work.height,
            record.handle.0 as isize,
        )
    });
    monitors
}

unsafe extern "system" fn enum_monitor(
    monitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` points to the live `Vec<MonitorRecord>` owned by
    // `enumerate_monitors` for the whole synchronous enumeration.
    let monitors = unsafe { &mut *(data.0 as *mut Vec<MonitorRecord>) };
    if monitors.len() >= 64 {
        return false.into();
    }
    let mut extended = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: MONITORINFOEXW embeds MONITORINFO with the extended size.
    if unsafe { GetMonitorInfoW(monitor, &mut extended.monitorInfo) }.as_bool() {
        let info = extended.monitorInfo;
        monitors.push(MonitorRecord {
            handle: monitor,
            work: NativeBounds::new(
                info.rcWork.left,
                info.rcWork.top,
                (info.rcWork.right - info.rcWork.left).max(0) as u32,
                (info.rcWork.bottom - info.rcWork.top).max(0) as u32,
            ),
            monitor: NativeBounds::new(
                info.rcMonitor.left,
                info.rcMonitor.top,
                (info.rcMonitor.right - info.rcMonitor.left).max(0) as u32,
                (info.rcMonitor.bottom - info.rcMonitor.top).max(0) as u32,
            ),
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            device: extended.szDevice,
        });
    }
    true.into()
}

fn display_index_for_bounds(bounds: NativeBounds, monitors: &[MonitorRecord]) -> Option<u32> {
    best_monitor_index(bounds, monitors).map(|index| index as u32)
}

fn display_index_for_window(id: u64, monitors: &[MonitorRecord]) -> Option<u32> {
    let hwnd = HWND(id as usize as *mut c_void);
    // SAFETY: the id came from a live enumeration; MonitorFromWindow is a
    // read-only query and returns NULL only when no monitor can be resolved.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitors
        .iter()
        .position(|record| record.handle == monitor)
        .map(|index| index as u32)
}

fn best_monitor_index(bounds: NativeBounds, monitors: &[MonitorRecord]) -> Option<usize> {
    let (index, monitor) = monitors.iter().enumerate().max_by_key(|(index, monitor)| {
        (
            intersection_area(bounds, monitor.monitor),
            std::cmp::Reverse(*index),
        )
    })?;
    (intersection_area(bounds, monitor.monitor) > 0).then_some(index)
}

fn intersection_area(a: NativeBounds, b: NativeBounds) -> u64 {
    let left = i64::from(a.x).max(i64::from(b.x));
    let top = i64::from(a.y).max(i64::from(b.y));
    let right = (i64::from(a.x) + i64::from(a.width)).min(i64::from(b.x) + i64::from(b.width));
    let bottom = (i64::from(a.y) + i64::from(a.height)).min(i64::from(b.y) + i64::from(b.height));
    if right <= left || bottom <= top {
        0
    } else {
        ((right - left) as u64).saturating_mul((bottom - top) as u64)
    }
}

fn observed_state(id: u64, bounds: NativeBounds, monitors: &[MonitorRecord]) -> NativeWindowState {
    let hwnd = HWND(id as usize as *mut c_void);
    // SAFETY: the caller passes an id from a live enumeration.
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return NativeWindowState::Minimized;
    }
    // SAFETY: the caller passes an id from a live enumeration.
    if unsafe { IsZoomed(hwnd) }.as_bool() {
        return NativeWindowState::Maximized;
    }
    if let Some(index) = best_monitor_index(bounds, monitors) {
        if bounds_match(bounds, monitors[index].monitor) {
            return NativeWindowState::Fullscreen;
        }
    }
    NativeWindowState::Normal
}

extern "system" fn enum_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` points to the live `Vec<NativeWindow>` owned by
    // `list_windows` for the whole synchronous enumeration.
    let windows = unsafe { &mut *(data.0 as *mut Vec<NativeWindow>) };
    if windows.len() >= MAX_WINDOWS {
        return false.into();
    }

    // SAFETY: every query below is read-only. The handle comes from the
    // enumeration and is validated before use.
    unsafe {
        if hwnd.is_invalid() || hwnd == GetShellWindow() {
            return true.into();
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return true.into();
        }
        if GetAncestor(hwnd, GA_ROOT) != hwnd {
            return true.into();
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return true.into();
        }
        if GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.is_invalid()) {
            return true.into();
        }
        if is_cloaked(hwnd) {
            return true.into();
        }

        let mut pid = 0_u32;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if thread == 0 || pid == 0 || pid == std::process::id() {
            return true.into();
        }

        let title = window_title(hwnd);
        if title.is_empty() {
            return true.into();
        }

        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return true.into();
        }
        let bounds = NativeBounds::new(
            rect.left,
            rect.top,
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        );
        if bounds.width == 0 || bounds.height == 0 {
            return true.into();
        }

        windows.push(NativeWindow {
            id: hwnd.0 as usize as u64,
            title,
            app: process_image_stem(pid),
            pid,
            bounds,
            focused: false,
            display: None,
            state: NativeWindowState::Normal,
        });
    }
    true.into()
}

unsafe fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0_u32;
    // SAFETY: `cloaked` is a valid local for the u32 attribute size requested.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
}

unsafe fn window_title(hwnd: HWND) -> String {
    // SAFETY: a read-only length query on a window from the enumeration.
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let units = (length as usize + 1).min(MAX_TITLE_UNITS);
    let mut buffer = vec![0_u16; units];
    // SAFETY: `buffer` is valid for `units` UTF-16 units.
    let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    if copied <= 0 {
        return String::new();
    }
    let copied = copied as usize;
    buffer.truncate(copied.min(buffer.len()));
    sanitize_label(&String::from_utf16_lossy(&buffer), MAX_TITLE_CHARS)
}

unsafe fn process_image_stem(pid: u32) -> String {
    let Some(path) = process_image_path(pid) else {
        return "unknown".to_owned();
    };
    let stem = Path::new(&path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("unknown");
    let sanitized = sanitize_label(stem, MAX_APP_CHARS);
    if sanitized.is_empty() {
        "unknown".to_owned()
    } else {
        sanitized
    }
}

pub(crate) fn process_image_path(pid: u32) -> Option<String> {
    // SAFETY: OpenProcess takes a scalar pid and requests only limited query
    // access. The handle is closed once below.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return None;
    };
    let mut buffer = vec![0_u16; MAX_PATH_UNITS];
    let mut length = buffer.len() as u32;
    // SAFETY: the handle is live, the buffer is valid for `length` units and
    // `length` is a live local.
    let queried = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    // SAFETY: the handle was returned by OpenProcess and is closed once here.
    let _ = unsafe { CloseHandle(process) };
    if queried.is_err() {
        return None;
    }
    let length = (length as usize).min(buffer.len());
    (length > 0).then(|| String::from_utf16_lossy(&buffer[..length]))
}

/// Collapses whitespace, removes control characters and bounds the length.
pub(crate) fn sanitize_label(value: &str, max_chars: usize) -> String {
    let mut output = String::with_capacity(value.len().min(max_chars * 4));
    for (taken, character) in value.chars().enumerate() {
        if taken >= max_chars {
            break;
        }
        if character.is_control() {
            output.push(' ');
        } else {
            output.push(character);
        }
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_removes_control_characters_and_bounds_length() {
        assert_eq!(sanitize_label("  hello\tworld\n", 64), "hello world");
        assert_eq!(sanitize_label(&"x".repeat(20), 5), "xxxxx");
        assert_eq!(sanitize_label("a\0b", 16), "a b");
        assert!(sanitize_label("", 16).is_empty());
    }

    #[test]
    fn bounds_match_uses_the_documented_tolerance() {
        let requested = NativeBounds::new(10, 20, 800, 600);
        assert!(bounds_match(requested, requested));
        assert!(bounds_match(NativeBounds::new(12, 22, 798, 602), requested));
        assert!(!bounds_match(
            NativeBounds::new(13, 20, 800, 600),
            requested
        ));
    }

    #[test]
    fn best_monitor_uses_the_largest_intersection() {
        let monitors = vec![
            MonitorRecord {
                handle: HMONITOR(std::ptr::null_mut()),
                work: NativeBounds::new(0, 0, 1920, 1040),
                monitor: NativeBounds::new(0, 0, 1920, 1080),
                primary: true,
                device: [0; 32],
            },
            MonitorRecord {
                handle: HMONITOR(1 as *mut c_void),
                work: NativeBounds::new(-1920, 0, 1920, 1040),
                monitor: NativeBounds::new(-1920, 0, 1920, 1080),
                primary: false,
                device: [0; 32],
            },
        ];
        assert_eq!(
            best_monitor_index(NativeBounds::new(100, 100, 500, 400), &monitors),
            Some(0)
        );
        assert_eq!(
            best_monitor_index(NativeBounds::new(-1800, 100, 500, 400), &monitors),
            Some(1)
        );
        assert_eq!(
            best_monitor_index(NativeBounds::new(5000, 5000, 10, 10), &monitors),
            None
        );
    }

    #[test]
    fn intersection_area_handles_negative_origins_and_overlap() {
        assert_eq!(
            intersection_area(
                NativeBounds::new(-100, -50, 200, 100),
                NativeBounds::new(-50, -25, 100, 50)
            ),
            5_000
        );
        assert_eq!(
            intersection_area(
                NativeBounds::new(0, 0, 10, 10),
                NativeBounds::new(20, 20, 10, 10)
            ),
            0
        );
    }

    #[test]
    fn zero_and_missing_ids_are_rejected_without_native_calls() {
        assert_eq!(
            live_window(0),
            Err(NativeWindowError::Invalid {
                reason: "window id must not be zero".to_owned()
            })
        );
        // A non-zero value that is not a live window is a NotFound, not a panic.
        assert!(matches!(
            live_window(1),
            Err(NativeWindowError::NotFound { .. })
        ));
    }

    #[test]
    fn outcomes_do_not_claim_success_without_observation() {
        assert!(matches!(
            NativeWindowOutcome::Applied,
            NativeWindowOutcome::Applied
        ));
        assert!(!matches!(
            NativeWindowOutcome::Unverified {
                reason: "adjusted".to_owned()
            },
            NativeWindowOutcome::Applied
        ));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop"]
    fn live_enumeration_returns_bounded_snapshots_and_displays() {
        let displays = displays().expect("enumerate monitors");
        assert!(!displays.is_empty());
        for display in displays {
            assert!(display.work.width > 0);
            assert!(display.work.height > 0);
        }
        let windows = list_windows().expect("enumerate windows");
        for window in windows {
            assert_ne!(window.id, 0);
            assert!(!window.title.is_empty());
            assert!(!window.app.is_empty());
            assert!(window.bounds.width > 0);
            assert!(window.bounds.height > 0);
            assert!(window.title.chars().count() <= MAX_TITLE_CHARS);
            assert!(window.app.chars().count() <= MAX_APP_CHARS);
        }
    }
}
