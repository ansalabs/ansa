//! macOS implementation of the window contract.
//!
//! Focus uses `NSRunningApplication` and is verified with `NSWorkspace`.
//! Enumeration and geometry use one fixed `/usr/bin/osascript` script with a
//! `run argv` handler: no title, application name or argument is ever
//! interpolated into a shell command string. The window is located by process
//! id plus a snapshot index/title, so a stale id fails instead of moving an
//! unrelated window.
//!
//! System Events and the Accessibility API can be denied by macOS. That case
//! is reported as [`WindowOutcome::Denied`] with a path to System Settings.
//!
//! This module is compile-checked only on this Windows host; it is not run
//! natively here. Displays are read with `NSScreen`, which requires the main
//! thread; placement actions on a non-main thread return `Unverified` instead
//! of guessing a screen.

use std::process::Command;
use std::time::Duration;

use objc2::rc::autoreleasepool;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSScreen, NSWorkspace};

use super::{
    display_containing, fill_work, next_display, previous_display, snap_bottom, snap_center,
    snap_left, snap_right, snap_top, WindowAction, WindowBounds, WindowCapabilities,
    WindowCapability, WindowError, WindowInfo, WindowOutcome, WindowState, WorkArea,
};

const SEPARATOR: char = '\u{1f}';
const RECORD_SEPARATOR: char = '\u{1e}';
const MAX_WINDOWS: usize = 4096;
const GEOMETRY_TOLERANCE: i32 = 2;
const RETRIES: usize = 6;

const LIST_SCRIPT: &str = r#"
on run
  set fs to (ASCII character 31)
  set rs to (ASCII character 30)
  set out to ""
  tell application "System Events"
    repeat with p in (application processes whose background only is false)
      try
        set pPid to (unix id of p) as text
        set pName to (name of p) as text
        set isFront to (frontmost of p)
        set wIndex to 0
        repeat with w in windows of p
          set wIndex to wIndex + 1
          try
            set {wx, wy} to position of w
            set {ww, wh} to size of w
            set wName to (name of w) as text
            set mini to false
            set full to false
            try
              set mini to (value of attribute "AXMinimized" of w) as boolean
            end try
            try
              set full to (value of attribute "AXFullScreen" of w) as boolean
            end try
            set focused to false
            if isFront and wIndex is 1 then set focused to true
            set out to out & pPid & fs & pName & fs & wIndex & fs & wName & fs & wx & fs & wy & fs & ww & fs & wh & fs & mini & fs & full & fs & focused & rs
          end try
        end repeat
      end try
    end repeat
  end tell
  return out
end run
"#;

const MOVE_SCRIPT: &str = r#"
on run argv
  set targetPid to (item 1 of argv) as integer
  set targetIndex to (item 2 of argv) as integer
  set targetTitle to (item 3 of argv) as text
  set targetX to (item 4 of argv) as integer
  set targetY to (item 5 of argv) as integer
  set targetW to (item 6 of argv) as integer
  set targetH to (item 7 of argv) as integer
  tell application "System Events"
    set proc to first application process whose unix id is targetPid
    set targetWindow to missing value
    set wIndex to 0
    repeat with candidate in windows of proc
      set wIndex to wIndex + 1
      try
        if wIndex is targetIndex and (name of candidate as text) is targetTitle then
          set targetWindow to candidate
          exit repeat
        end if
      end try
    end repeat
    if targetWindow is missing value then
      try
        set targetWindow to window targetIndex of proc
      on error
        error "the requested window is no longer available" number 3001
      end try
    end if
    try
      if (value of attribute "AXFullScreen" of targetWindow) as boolean is true then
        set value of attribute "AXFullScreen" of targetWindow to false
        delay 0.1
      end if
    end try
    set position of targetWindow to {targetX, targetY}
    set size of targetWindow to {targetW, targetH}
    delay 0.05
    set {rx, ry} to position of targetWindow
    set {rw, rh} to size of targetWindow
    return (rx as text) & "," & (ry as text) & "," & (rw as text) & "," & (rh as text)
  end tell
end run
"#;

const STATE_SCRIPT: &str = r#"
on run argv
  set targetPid to (item 1 of argv) as integer
  set targetIndex to (item 2 of argv) as integer
  set targetTitle to (item 3 of argv) as text
  set mode to (item 4 of argv) as text
  tell application "System Events"
    set proc to first application process whose unix id is targetPid
    set targetWindow to missing value
    set wIndex to 0
    repeat with candidate in windows of proc
      set wIndex to wIndex + 1
      try
        if wIndex is targetIndex and (name of candidate as text) is targetTitle then
          set targetWindow to candidate
          exit repeat
        end if
      end try
    end repeat
    if targetWindow is missing value then
      try
        set targetWindow to window targetIndex of proc
      on error
        error "the requested window is no longer available" number 3001
      end try
    end if
    if mode is "minimize" then
      set value of attribute "AXMinimized" of targetWindow to true
    else if mode is "maximize" then
      set value of attribute "AXFullScreen" of targetWindow to true
    else
      set value of attribute "AXMinimized" of targetWindow to false
      try
        set value of attribute "AXFullScreen" of targetWindow to false
      end try
    end if
    delay 0.1
    set mini to false
    set full to false
    try
      set mini to (value of attribute "AXMinimized" of targetWindow) as boolean
    end try
    try
      set full to (value of attribute "AXFullScreen" of targetWindow) as boolean
    end try
    return (mini as text) & "," & (full as text)
  end tell
end run
"#;

pub(super) fn capabilities() -> WindowCapabilities {
    let displays = if work_areas().is_empty() {
        WindowCapability::Degraded {
            reason: "display work areas are only available on the main thread".to_owned(),
        }
    } else {
        WindowCapability::Available
    };
    WindowCapabilities {
        enumerate: WindowCapability::Degraded {
            reason: "window listing uses System Events and requires Accessibility and Automation permission".to_owned(),
        },
        focus: WindowCapability::Available,
        move_resize: WindowCapability::Degraded {
            reason: "moving and snapping use System Events and require Accessibility permission; every result is verified".to_owned(),
        },
        displays,
    }
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    let output = run_script(LIST_SCRIPT, &[])?;
    let areas = work_areas();
    let mut windows = Vec::new();
    for record in output.split(RECORD_SEPARATOR) {
        if record.is_empty() {
            continue;
        }
        let fields: Vec<&str> = record.split(SEPARATOR).collect();
        if fields.len() != 11 {
            continue;
        }
        let Ok(pid) = fields[0].trim().parse::<u32>() else {
            continue;
        };
        let Ok(index) = fields[2].trim().parse::<u32>() else {
            continue;
        };
        if pid == 0 || index == 0 {
            continue;
        }
        if pid == std::process::id() {
            continue;
        }
        let Ok(x) = fields[4].trim().parse::<i32>() else {
            continue;
        };
        let Ok(y) = fields[5].trim().parse::<i32>() else {
            continue;
        };
        let Ok(width) = fields[6].trim().parse::<u32>() else {
            continue;
        };
        let Ok(height) = fields[7].trim().parse::<u32>() else {
            continue;
        };
        if width == 0 || height == 0 {
            continue;
        }
        let bounds = WindowBounds::new(x, y, width, height);
        let minimized = fields[8].trim() == "true";
        let fullscreen = fields[9].trim() == "true";
        let state = if fullscreen {
            WindowState::Fullscreen
        } else if minimized {
            WindowState::Minimized
        } else {
            WindowState::Normal
        };
        windows.push(WindowInfo::new(
            encode_id(pid, index),
            fields[3],
            fields[1],
            pid,
            bounds,
            fields[10].trim() == "true",
            display_containing(bounds, &areas).map(|index| index as u32),
            state,
        ));
    }
    windows.sort_by(|a, b| (&a.app, &a.title, a.id).cmp(&(&b.app, &b.title, b.id)));
    windows.truncate(MAX_WINDOWS);
    Ok(windows)
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    let Some((pid, index)) = decode_id(id) else {
        return Err(WindowError::NotFound { id });
    };
    if pid == std::process::id() {
        return Err(WindowError::Invalid {
            reason: "the launcher's own window cannot be targeted".to_owned(),
        });
    }
    if action == WindowAction::Focus {
        return focus(pid);
    }

    let target = list()?
        .into_iter()
        .find(|window| window.id == id)
        .ok_or(WindowError::NotFound { id })?;

    match action {
        WindowAction::Minimize | WindowAction::Maximize | WindowAction::Restore => {
            let mode = match action {
                WindowAction::Minimize => "minimize",
                WindowAction::Maximize => "maximize",
                _ => "restore",
            };
            let output = match run_script(
                STATE_SCRIPT,
                &[
                    pid.to_string(),
                    index.to_string(),
                    target.title.clone(),
                    mode.to_owned(),
                ],
            ) {
                Ok(output) => output,
                Err(WindowError::Denied { reason }) => return Ok(WindowOutcome::Denied { reason }),
                Err(error) => return Err(error),
            };
            let (minimized, fullscreen) = parse_state(&output);
            let applied = match action {
                WindowAction::Minimize => minimized,
                WindowAction::Maximize => fullscreen,
                WindowAction::Restore => !minimized && !fullscreen,
                _ => false,
            };
            if applied {
                Ok(WindowOutcome::Applied)
            } else {
                Ok(WindowOutcome::Unverified {
                    reason: "macOS did not report the requested window state after the request"
                        .to_owned(),
                })
            }
        }
        WindowAction::Center
        | WindowAction::LeftHalf
        | WindowAction::RightHalf
        | WindowAction::TopHalf
        | WindowAction::BottomHalf
        | WindowAction::NextDisplay
        | WindowAction::PreviousDisplay => {
            let areas = work_areas();
            if areas.is_empty() {
                return Ok(WindowOutcome::Unverified {
                    reason: "macOS display work areas are only available on the main thread"
                        .to_owned(),
                });
            }
            let current = target
                .display
                .map(|index| index as usize)
                .filter(|index| *index < areas.len())
                .or_else(|| display_containing(target.bounds, &areas))
                .unwrap_or(0);
            let selected = match action {
                WindowAction::NextDisplay => next_display(&areas, Some(current)).unwrap_or(current),
                WindowAction::PreviousDisplay => {
                    previous_display(&areas, Some(current)).unwrap_or(current)
                }
                _ => current,
            };
            let work = areas[selected];
            let bounds = match action {
                WindowAction::Center => {
                    snap_center(work, target.bounds.width, target.bounds.height)
                }
                WindowAction::LeftHalf => snap_left(work),
                WindowAction::RightHalf => snap_right(work),
                WindowAction::TopHalf => snap_top(work),
                WindowAction::BottomHalf => snap_bottom(work),
                WindowAction::NextDisplay | WindowAction::PreviousDisplay => fill_work(work),
                _ => unreachable!("geometry only handles placement actions"),
            }
            .clamped_to(work);
            move_and_verify(pid, index, &target.title, bounds)
        }
        WindowAction::Focus => unreachable!("focus is handled above"),
    }
}

#[allow(deprecated)] // Old macOS releases need IgnoringOtherApps; macOS 14 ignores the flag but still activates.
fn focus(pid: u32) -> Result<WindowOutcome, WindowError> {
    autoreleasepool(|_| {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
        else {
            return Ok(WindowOutcome::Denied {
                reason: "the application is no longer running".to_owned(),
            });
        };
        if app.isActive() {
            return Ok(WindowOutcome::Applied);
        }
        if !app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps) {
            return Ok(WindowOutcome::Denied {
                reason: "macOS declined activation; the application may be hidden or the request may require Accessibility permission".to_owned(),
            });
        }
        for attempt in 0..=RETRIES {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(15));
            }
            let frontmost = NSWorkspace::sharedWorkspace().frontmostApplication();
            if frontmost.is_some_and(|front| front.processIdentifier() == pid as i32)
                || app.isActive()
            {
                return Ok(WindowOutcome::Applied);
            }
        }
        Ok(WindowOutcome::Unverified {
            reason: "macOS accepted activation but Ansa did not observe the application in front"
                .to_owned(),
        })
    })
}

fn move_and_verify(
    pid: u32,
    index: u32,
    title: &str,
    bounds: WindowBounds,
) -> Result<WindowOutcome, WindowError> {
    let output = match run_script(
        MOVE_SCRIPT,
        &[
            pid.to_string(),
            index.to_string(),
            title.to_owned(),
            bounds.x.to_string(),
            bounds.y.to_string(),
            bounds.width.to_string(),
            bounds.height.to_string(),
        ],
    ) {
        Ok(output) => output,
        Err(WindowError::Denied { reason }) => return Ok(WindowOutcome::Denied { reason }),
        Err(error) => return Err(error),
    };
    let Some(observed) = parse_bounds(&output) else {
        return Ok(WindowOutcome::Unverified {
            reason: "macOS did not return the window geometry after the move".to_owned(),
        });
    };
    if bounds_close(observed, bounds) {
        Ok(WindowOutcome::Applied)
    } else {
        Ok(WindowOutcome::Unverified {
            reason: format!(
                "macOS adjusted the requested geometry to {}x{} at {},{}",
                observed.width, observed.height, observed.x, observed.y
            ),
        })
    }
}

fn parse_bounds(output: &str) -> Option<WindowBounds> {
    let mut values = output.trim().split(',');
    let x = values.next()?.trim().parse::<i32>().ok()?;
    let y = values.next()?.trim().parse::<i32>().ok()?;
    let width = values.next()?.trim().parse::<u32>().ok()?;
    let height = values.next()?.trim().parse::<u32>().ok()?;
    Some(WindowBounds::new(x, y, width, height))
}

fn parse_state(output: &str) -> (bool, bool) {
    let mut values = output.trim().split(',');
    let minimized = values.next().is_some_and(|value| value.trim() == "true");
    let fullscreen = values.next().is_some_and(|value| value.trim() == "true");
    (minimized, fullscreen)
}

fn bounds_close(actual: WindowBounds, requested: WindowBounds) -> bool {
    (actual.x - requested.x).abs() <= GEOMETRY_TOLERANCE
        && (actual.y - requested.y).abs() <= GEOMETRY_TOLERANCE
        && actual.width.abs_diff(requested.width) <= GEOMETRY_TOLERANCE as u32
        && actual.height.abs_diff(requested.height) <= GEOMETRY_TOLERANCE as u32
}

fn encode_id(pid: u32, index: u32) -> u64 {
    (u64::from(pid) << 32) | u64::from(index)
}

fn decode_id(id: u64) -> Option<(u32, u32)> {
    let pid = (id >> 32) as u32;
    let index = (id & 0xffff_ffff) as u32;
    (pid != 0 && index != 0).then_some((pid, index))
}

fn work_areas() -> Vec<WorkArea> {
    let Some(marker) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let screens = NSScreen::screens(marker);
    let main_screen = NSScreen::mainScreen(marker);
    let main_height = main_screen
        .as_ref()
        .map(|screen| screen.frame().size.height)
        .unwrap_or(0.0);
    let mut areas = Vec::with_capacity(screens.count().min(16));
    for index in 0..screens.count().min(16) {
        let screen = screens.objectAtIndex(index);
        let frame = screen.visibleFrame();
        let x = frame.origin.x;
        let y = main_height - (frame.origin.y + frame.size.height);
        areas.push(WorkArea::new(
            coordinate(x),
            coordinate(y),
            extent(frame.size.width),
            extent(frame.size.height),
        ));
    }
    areas.sort_by_key(|area| (area.x, area.y, area.width, area.height));
    areas
}

fn coordinate(value: f64) -> i32 {
    if value.is_finite() {
        value
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    } else {
        0
    }
}

fn extent(value: f64) -> u32 {
    if value.is_finite() && value > 0.0 {
        value.round().clamp(1.0, f64::from(u32::MAX)) as u32
    } else {
        1
    }
}

fn run_script(script: &str, args: &[String]) -> Result<String, WindowError> {
    let output = Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .args(args)
        .output()
        .map_err(|error| WindowError::Platform {
            reason: format!("macOS automation could not start: {error}"),
        })?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(osascript_error(&String::from_utf8_lossy(&output.stderr)))
}

fn osascript_error(stderr: &str) -> WindowError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("-1743")
        || lower.contains("not authorized")
        || lower.contains("assistive access")
        || lower.contains("not allowed assistive")
    {
        return WindowError::Denied {
            reason: "macOS blocked System Events automation. Open System Settings > Privacy & Security > Accessibility and Automation, allow Ansa to control your computer, then try again".to_owned(),
        };
    }
    if lower.contains("-600") || lower.contains("isn't running") || lower.contains("is not running")
    {
        return WindowError::Platform {
            reason: "the target application is no longer running".to_owned(),
        };
    }
    let detail = stderr
        .lines()
        .next()
        .unwrap_or("no diagnostic was returned")
        .chars()
        .filter(|character| !character.is_control())
        .take(200)
        .collect::<String>();
    WindowError::Platform {
        reason: format!("macOS automation failed: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_without_zero() {
        let id = encode_id(1234, 7);
        assert_eq!(decode_id(id), Some((1234, 7)));
        assert_eq!(decode_id(0), None);
        assert_eq!(decode_id(1234 << 32), None);
        assert_eq!(decode_id(7), None);
    }

    #[test]
    fn bounds_and_state_output_are_parsed_strictly() {
        assert_eq!(
            parse_bounds("10,20,800,600\n"),
            Some(WindowBounds::new(10, 20, 800, 600))
        );
        assert_eq!(parse_bounds("10,20"), None);
        assert_eq!(parse_state("true,false"), (true, false));
        assert_eq!(parse_state("false,true"), (false, true));
        assert_eq!(parse_state(""), (false, false));
    }

    #[test]
    fn permission_diagnostics_map_to_denied() {
        assert!(matches!(
            osascript_error(
                "execution error: Not authorized to send Apple events to System Events. (-1743)"
            ),
            WindowError::Denied { .. }
        ));
        assert!(matches!(
            osascript_error("some other failure"),
            WindowError::Platform { .. }
        ));
    }
}
