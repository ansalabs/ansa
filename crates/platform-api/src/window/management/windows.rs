use std::collections::VecDeque;
use std::sync::Mutex;

use ansa_platform_windows::window::{self as native, management as win};
pub use ansa_platform_windows::FocusTarget as Target;

use super::super::windows_imp::{map_error, to_bounds, to_native_bounds, to_outcome};
use super::super::{list_windows, WindowError, WindowOutcome};
use super::*;

pub fn capture_foreground() -> Option<Target> {
    ansa_platform_windows::capture_foreground_target(None)
}

pub fn capture_window(id: u64, pid: u32) -> Option<Target> {
    win::capture(id, pid)
}

pub fn target_id(target: &Target) -> u64 {
    win::id(target)
}

pub fn validate(target: &Target) -> Result<(), WindowError> {
    win::validate(target).map_err(map_error)
}

pub fn request_focus(target: &Target) -> Result<(), WindowError> {
    win::request_focus(target).map_err(map_error)
}

pub fn icon_source(target: &Target) -> Option<String> {
    win::icon_source(target)
}

#[derive(Debug)]
pub struct DisplayInfo {
    pub work: WorkArea,
    pub primary: bool,
    pub name: String,
    pub resolution: (u32, u32),
}

pub fn displays() -> Result<Vec<DisplayInfo>, WindowError> {
    let _pixels = win::PhysicalPixels::enter().map_err(map_error)?;
    Ok(native::displays()
        .map_err(map_error)?
        .into_iter()
        .map(|display| DisplayInfo {
            work: WorkArea::from_bounds(to_bounds(display.work)),
            primary: display.primary,
            name: display.device,
            resolution: (display.bounds.width, display.bounds.height),
        })
        .collect())
}

pub fn capture_placement(target: &Target) -> Result<(WindowBounds, WorkArea, bool), WindowError> {
    let _pixels = win::PhysicalPixels::enter().map_err(map_error)?;
    let placement = win::placement(target).map_err(map_error)?;
    Ok((
        to_bounds(placement.frame),
        WorkArea::from_bounds(to_bounds(placement.work)),
        placement.state == native::NativeWindowState::Maximized,
    ))
}

struct Change {
    target: Target,
    original: win::Placement,
    expected: win::Placement,
    action: Operation,
    cycle: usize,
}

static HISTORY: Mutex<VecDeque<Change>> = Mutex::new(VecDeque::new());
const HISTORY_LIMIT: usize = 64;
const WINDOW_HISTORY_LIMIT: usize = 4;

/// Applies an operation to the supplied identity. Call on a worker thread.
pub fn apply(
    target: &Target,
    action: Operation,
    preferences: Preferences,
) -> Result<WindowOutcome, WindowError> {
    use win::StateAction;
    let _pixels = win::PhysicalPixels::enter().map_err(map_error)?;
    let mut history = HISTORY.lock().map_err(|_| WindowError::Platform {
        reason: "Window placement history is unavailable".into(),
    })?;
    let index = history
        .iter()
        .rposition(|entry| win::same_window(&entry.target, target));
    let current = win::placement(target).map_err(map_error)?;
    let previous = index.and_then(|index| history.get(index));
    if action == Undo {
        let Some(previous) = previous else {
            return Ok(denied(
                "There is no previous ANSA placement for this window",
            ));
        };
        let outcome =
            to_outcome(win::restore_previous(target, &previous.original).map_err(map_error)?);
        if outcome == WindowOutcome::Applied {
            history.remove(index.expect("history entry matched"));
        }
        return Ok(outcome);
    }
    let cycle = previous.filter(|entry| {
        (preferences.cycle_fractions || preferences.cycle_displays)
            && entry.action == action
            && entry.expected.frame == current.frame
            && entry.expected.state == current.state
            && entry.expected.work == current.work
    });
    let cycle_index = cycle.map_or(0, |entry| (entry.cycle + 1) % 3);
    let fraction = if preferences.cycle_fractions && !preferences.cycle_displays {
        cycle_index
    } else {
        0
    };
    let mut effective = cycled_fraction(action, fraction);
    if preferences.cycle_displays && cycle.is_some() {
        if let Tile(region) = action {
            let displays = native::displays().map_err(map_error)?;
            if displays.len() > 1 {
                effective = TileOnDisplay {
                    region,
                    work: WorkArea::from_bounds(to_bounds(
                        displays[(current.display + 1) % displays.len()].work,
                    )),
                    maximize: false,
                };
            }
        }
    }
    let work = WorkArea::from_bounds(to_bounds(current.work));
    let mut frame = to_bounds(current.frame);
    if matches!(effective, Move(..) | Position { .. })
        && matches!(
            current.state,
            native::NativeWindowState::Minimized | native::NativeWindowState::Maximized
        )
    {
        let restored = win::state(target, StateAction::Restore).map_err(map_error)?;
        if restored != native::NativeWindowOutcome::Applied {
            return Ok(to_outcome(restored));
        }
        frame = to_bounds(win::placement(target).map_err(map_error)?.frame);
    }
    let inner = WorkArea::from_bounds(Region::FULL.bounds(work, preferences.gaps));
    let result = match effective {
        Maximize => win::state(target, StateAction::Maximize),
        Minimize => win::state(target, StateAction::Minimize),
        MinimizeDisplay => return minimize_display(current.display),
        Restore => win::state(target, StateAction::Restore),
        ToggleMaximize => win::state(target, StateAction::ToggleMaximize),
        ToggleTopmost => win::state(target, StateAction::ToggleTopmost),
        ToggleFullscreen | WorkspaceStep(_) | Workspace(_) => {
            return Ok(WindowOutcome::Unsupported {
                reason: "Windows does not expose a generic native fullscreen operation".into(),
            })
        }
        Close => win::state(target, StateAction::Close),
        Focus => win::state(target, StateAction::Focus),
        FocusStep { step, same_app } => {
            let next = navigation_target(target, step, same_app)?;
            win::state(&next, StateAction::Focus)
        }
        Tile(_) | Move(..) | Grow(_) | MaxWidth | MaxHeight => {
            let bounds = effective
                .placement_bounds(
                    frame,
                    work,
                    preferences.gaps,
                    preferences.resize_increment.unwrap_or(80),
                    preferences.movement_increment,
                )
                .expect("handled rectangular placement");
            win::set_frame(
                target,
                to_native_bounds(bounds),
                !matches!(effective, Move(..)),
            )
        }
        Preset {
            geometry,
            display,
            use_gaps,
        } => {
            if let Some(destination) = display {
                if !native::displays()
                    .map_err(map_error)?
                    .iter()
                    .any(|display| WorkArea::from_bounds(to_bounds(display.work)) == destination)
                {
                    return Ok(denied("The preset's display work area is unavailable"));
                }
            }
            let gaps = if use_gaps {
                preferences.gaps
            } else {
                Gaps::default()
            };
            let bounds = geometry.bounds(display.unwrap_or(work), gaps);
            win::set_frame(target, to_native_bounds(bounds), true)
        }
        Resize { width, height } => {
            let bounds = WindowBounds::new(frame.x, frame.y, width, height).clamped_to(inner);
            win::set_frame(target, to_native_bounds(bounds), true)
        }
        Position { x, y } => {
            let x = anchor(
                inner.x.saturating_add(x),
                frame.width,
                inner.x,
                inner.width,
                Keep,
            );
            let y = anchor(
                inner.y.saturating_add(y),
                frame.height,
                inner.y,
                inner.height,
                Keep,
            );
            win::set_frame(
                target,
                to_native_bounds(WindowBounds::new(x, y, frame.width, frame.height)),
                false,
            )
        }
        TileOnDisplay {
            region,
            work: destination,
            maximize,
        } => {
            if !native::displays()
                .map_err(map_error)?
                .iter()
                .any(|display| WorkArea::from_bounds(to_bounds(display.work)) == destination)
            {
                return Ok(denied("The saved display work area is unavailable"));
            }
            if maximize && work == destination {
                win::state(target, StateAction::Maximize)
            } else {
                let result = win::set_frame(
                    target,
                    to_native_bounds(region.bounds(destination, preferences.gaps)),
                    true,
                )
                .map_err(map_error)?;
                if maximize && result == native::NativeWindowOutcome::Applied {
                    win::state(target, StateAction::Maximize)
                } else {
                    Ok(result)
                }
            }
        }
        DisplayStep(_) | Display(_) => {
            let areas = native::displays().map_err(map_error)?;
            if areas.len() < 2 {
                return Ok(denied("No other display is connected"));
            }
            let destination = match effective {
                DisplayStep(step) => {
                    (current.display as i32 + step).rem_euclid(areas.len() as i32) as usize
                }
                Display(work) => areas
                    .iter()
                    .position(|area| WorkArea::from_bounds(to_bounds(area.work)) == work)
                    .unwrap_or(areas.len()),
                _ => unreachable!(),
            };
            let Some(area) = areas.get(destination) else {
                return Ok(denied("The destination display is unavailable"));
            };
            let destination = WorkArea::from_bounds(to_bounds(area.work));
            let resize = current.state != native::NativeWindowState::Normal
                || frame.width > destination.width
                || frame.height > destination.height
                || preferences.scale_on_display;
            let bounds = if preferences.scale_on_display {
                Region::capture(frame, work).bounds(destination, Gaps::default())
            } else {
                relative_move(frame, work, destination)
            };
            win::set_frame(target, to_native_bounds(bounds), resize)
        }
        Undo => unreachable!(),
    }
    .map_err(map_error)?;
    let records_geometry = matches!(
        effective,
        Tile(_)
            | TileOnDisplay { .. }
            | Preset { .. }
            | Position { .. }
            | Resize { .. }
            | Move(..)
            | Grow(_)
            | MaxHeight
            | MaxWidth
            | Maximize
            | ToggleMaximize
            | Display(_)
            | DisplayStep(_)
    );
    if let Some(expected) = records_geometry
        .then(|| win::placement(target).ok())
        .flatten()
        .filter(|expected| current.frame != expected.frame || current.state != expected.state)
    {
        let original = cycle.map_or_else(|| current, |entry| entry.original.clone());
        if let Some(index) = index.filter(|_| cycle.is_some()) {
            history.remove(index);
        } else {
            let mut same = history.iter().enumerate().filter_map(|(index, entry)| {
                win::same_window(&entry.target, target).then_some(index)
            });
            if let Some(first) = same
                .next()
                .filter(|_| same.count() >= WINDOW_HISTORY_LIMIT - 1)
            {
                history.remove(first);
            }
        }
        if history.len() == HISTORY_LIMIT {
            history.pop_front();
        }
        history.push_back(Change {
            target: target.clone(),
            original,
            expected,
            action,
            cycle: cycle_index,
        });
    }
    Ok(to_outcome(result))
}

pub fn navigation_target(
    target: &Target,
    step: i32,
    same_app: bool,
) -> Result<Target, WindowError> {
    validate(target)?;
    let windows = list_windows()?;
    let id = target_id(target);
    let active = windows
        .iter()
        .find(|row| row.id == id)
        .ok_or(WindowError::NotFound { id })?;
    let candidates: Vec<_> = windows
        .iter()
        .filter(|row| !same_app || row.app == active.app)
        .collect();
    if candidates.len() < 2 {
        return Err(WindowError::Denied {
            reason: "No other matching window is open".into(),
        });
    }
    let Some(index) = candidates.iter().position(|row| row.id == active.id) else {
        return Err(WindowError::NotFound { id });
    };
    let next = candidates[(index as i32 + step).rem_euclid(candidates.len() as i32) as usize];
    capture_window(next.id, next.pid).ok_or(WindowError::NotFound { id: next.id })
}

fn minimize_display(display: usize) -> Result<WindowOutcome, WindowError> {
    use super::super::WindowState;
    let mut total = 0;
    let mut minimized = 0;
    for window in list_windows()?
        .into_iter()
        .filter(|row| row.display == Some(display as u32) && row.state != WindowState::Minimized)
    {
        total += 1;
        let Some(target) = capture_window(window.id, window.pid) else {
            continue;
        };
        if win::state(&target, win::StateAction::Minimize)
            .is_ok_and(|outcome| outcome == native::NativeWindowOutcome::Applied)
        {
            minimized += 1;
        }
    }
    if minimized == total {
        Ok(WindowOutcome::Applied)
    } else {
        Ok(WindowOutcome::Unverified {
            reason: format!("Minimized {minimized} of {total} windows on this display"),
        })
    }
}

fn denied(reason: &str) -> WindowOutcome {
    WindowOutcome::Denied {
        reason: reason.into(),
    }
}
