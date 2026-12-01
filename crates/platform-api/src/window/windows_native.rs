//! Windows dispatch for `ansa-platform-api::window`.
//!
//! All native work lives in `ansa-platform-windows`; this module converts the
//! native snapshots into the platform-neutral contract and computes snap
//! rectangles with the pure helpers from the parent module.

use super::{
    display_containing, fill_work, next_display, previous_display, snap_bottom, snap_center,
    snap_left, snap_right, snap_top, WindowAction, WindowBounds, WindowCapabilities, WindowError,
    WindowInfo, WindowOutcome, WindowState, WorkArea,
};
use ansa_platform_windows::window as native;

pub(super) fn capabilities() -> WindowCapabilities {
    // The Win32 operations are all implemented. A specific foreground request
    // can still be denied by the foreground lock; that is an outcome, not a
    // capability.
    WindowCapabilities::all_available()
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    let windows = native::list_windows().map_err(map_error)?;
    Ok(windows
        .into_iter()
        .map(|window| {
            WindowInfo::new(
                window.id,
                window.title,
                window.app,
                window.pid,
                to_bounds(window.bounds),
                window.focused,
                window.display,
                to_state(window.state),
            )
        })
        .collect())
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    let outcome = match action {
        WindowAction::Focus => native::focus_window(id),
        WindowAction::Minimize => native::minimize_window(id),
        WindowAction::Maximize => native::maximize_window(id),
        WindowAction::Restore => native::restore_window(id),
        WindowAction::Center
        | WindowAction::LeftHalf
        | WindowAction::RightHalf
        | WindowAction::TopHalf
        | WindowAction::BottomHalf
        | WindowAction::NextDisplay
        | WindowAction::PreviousDisplay => return geometry(id, action),
    }
    .map_err(map_error)?;
    Ok(to_outcome(outcome))
}

fn geometry(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    let windows = native::list_windows().map_err(map_error)?;
    let target = windows
        .iter()
        .find(|window| window.id == id)
        .ok_or(WindowError::NotFound { id })?;
    let displays = native::displays().map_err(map_error)?;
    let areas: Vec<WorkArea> = displays
        .iter()
        .map(|display| WorkArea::from_bounds(to_bounds(display.work)))
        .collect();
    if areas.is_empty() {
        return Ok(WindowOutcome::Unverified {
            reason: "Windows did not report a work area for this display".to_owned(),
        });
    }

    let current = target
        .display
        .map(|index| index as usize)
        .filter(|index| *index < areas.len())
        .or_else(|| display_containing(to_bounds(target.bounds), &areas))
        .unwrap_or(0);

    let selected = match action {
        WindowAction::NextDisplay => next_display(&areas, Some(current)).unwrap_or(current),
        WindowAction::PreviousDisplay => previous_display(&areas, Some(current)).unwrap_or(current),
        _ => current,
    };
    let work = areas[selected];
    let target_bounds = match action {
        WindowAction::Center => {
            snap_center(work, target.bounds.width, target.bounds.height).clamped_to(work)
        }
        WindowAction::LeftHalf => snap_left(work).clamped_to(work),
        WindowAction::RightHalf => snap_right(work).clamped_to(work),
        WindowAction::TopHalf => snap_top(work).clamped_to(work),
        WindowAction::BottomHalf => snap_bottom(work).clamped_to(work),
        WindowAction::NextDisplay | WindowAction::PreviousDisplay => {
            fill_work(work).clamped_to(work)
        }
        _ => unreachable!("geometry only handles placement actions"),
    };

    let outcome =
        native::set_window_bounds(id, to_native_bounds(target_bounds)).map_err(map_error)?;
    Ok(to_outcome(outcome))
}

pub(super) fn to_bounds(bounds: native::NativeBounds) -> WindowBounds {
    WindowBounds::new(bounds.x, bounds.y, bounds.width, bounds.height)
}

pub(super) fn to_native_bounds(bounds: WindowBounds) -> native::NativeBounds {
    native::NativeBounds::new(bounds.x, bounds.y, bounds.width, bounds.height)
}

fn to_state(state: native::NativeWindowState) -> WindowState {
    match state {
        native::NativeWindowState::Normal => WindowState::Normal,
        native::NativeWindowState::Minimized => WindowState::Minimized,
        native::NativeWindowState::Maximized => WindowState::Maximized,
        native::NativeWindowState::Fullscreen => WindowState::Fullscreen,
    }
}

pub(super) fn to_outcome(outcome: native::NativeWindowOutcome) -> WindowOutcome {
    match outcome {
        native::NativeWindowOutcome::Applied => WindowOutcome::Applied,
        native::NativeWindowOutcome::Unverified { reason } => WindowOutcome::Unverified { reason },
        native::NativeWindowOutcome::Denied { reason } => WindowOutcome::Denied { reason },
    }
}

pub(super) fn map_error(error: native::NativeWindowError) -> WindowError {
    match error {
        native::NativeWindowError::NotFound { id } => WindowError::NotFound { id },
        native::NativeWindowError::Invalid { reason } => WindowError::Invalid { reason },
        native::NativeWindowError::Platform { reason } => WindowError::Platform { reason },
    }
}
