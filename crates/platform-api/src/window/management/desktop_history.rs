//! In-memory history for native placement adapters.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{cycled_fraction, relative_move, Gaps, Operation, Preferences, Region};
use crate::window::{next_display, previous_display, WindowBounds, WorkArea};

const MAX_WINDOWS: usize = 64;
const MAX_AGE: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Placement<S> {
    pub frame: WindowBounds,
    pub work: WorkArea,
    pub state: S,
}

struct Entry<K, S> {
    key: K,
    original: Placement<S>,
    expected: Placement<S>,
    operation: Operation,
    cycle: usize,
    observed: Instant,
}

pub(crate) struct DesktopHistory<K, S>(VecDeque<Entry<K, S>>);

impl<K: PartialEq, S: Copy + Eq> DesktopHistory<K, S> {
    pub const fn new() -> Self {
        Self(VecDeque::new())
    }

    fn previous(&self, key: &K, current: Placement<S>) -> Option<&Entry<K, S>> {
        self.0.iter().find(|entry| {
            &entry.key == key && entry.expected == current && entry.observed.elapsed() < MAX_AGE
        })
    }

    pub fn original(&self, key: &K, current: Placement<S>) -> Option<Placement<S>> {
        self.previous(key, current).map(|entry| entry.original)
    }

    pub fn cycle(&self, key: &K, current: Placement<S>, operation: Operation) -> usize {
        self.previous(key, current)
            .filter(|entry| entry.operation == operation)
            .map_or(0, |entry| entry.cycle.saturating_add(1))
    }

    pub fn record(
        &mut self,
        key: K,
        before: Placement<S>,
        after: Placement<S>,
        operation: Operation,
        cycle: usize,
    ) {
        if before == after {
            return;
        }
        let original = self.original(&key, before).unwrap_or(before);
        self.forget(&key);
        if self.0.len() == MAX_WINDOWS {
            self.0.pop_front();
        }
        self.0.push_back(Entry {
            key,
            original,
            expected: after,
            operation,
            cycle,
            observed: Instant::now(),
        });
    }

    pub fn forget(&mut self, key: &K) {
        self.0.retain(|entry| &entry.key != key);
    }
}

/// Resolve rectangular intent using the same gaps, cycle, and dimensions on
/// every desktop. `work` is the current monitor's usable coordinate rectangle.
pub(crate) fn desktop_bounds(
    operation: Operation,
    frame: WindowBounds,
    work: WorkArea,
    displays: &[WorkArea],
    preferences: Preferences,
    cycle: usize,
) -> Option<WindowBounds> {
    let current = displays.iter().position(|area| *area == work);
    let inner = WorkArea::from_bounds(Region::FULL.bounds(work, preferences.gaps));
    Some(match operation {
        Operation::Tile(region) if preferences.cycle_displays && cycle > 0 => {
            let next = next_display(displays, current)?;
            region.bounds(displays[next], preferences.gaps)
        }
        Operation::DisplayStep(step) => {
            if displays.len() < 2 || step == 0 {
                return None;
            }
            let next = if step > 0 {
                next_display(displays, current)?
            } else {
                previous_display(displays, current)?
            };
            transfer_display(frame, work, displays[next], preferences.scale_on_display)
        }
        Operation::Display(destination) if displays.contains(&destination) => {
            transfer_display(frame, work, destination, preferences.scale_on_display)
        }
        Operation::Preset {
            geometry,
            display,
            use_gaps,
        } => {
            let destination = display.unwrap_or(work);
            if !displays.contains(&destination) {
                return None;
            }
            geometry.bounds(
                destination,
                if use_gaps {
                    preferences.gaps
                } else {
                    Gaps::default()
                },
            )
        }
        Operation::TileOnDisplay {
            region,
            work,
            maximize: false,
        } if displays.contains(&work) => region.bounds(work, preferences.gaps),
        Operation::Resize { width, height } => {
            WindowBounds::new(frame.x, frame.y, width, height).clamped_to(inner)
        }
        Operation::Position { x, y } => WindowBounds::new(
            inner.x.saturating_add(x),
            inner.y.saturating_add(y),
            frame.width,
            frame.height,
        )
        .clamped_to(inner),
        other => {
            let fraction = if preferences.cycle_fractions && !preferences.cycle_displays {
                cycle
            } else {
                0
            };
            cycled_fraction(other, fraction).placement_bounds(
                frame,
                work,
                preferences.gaps,
                preferences.resize_increment.unwrap_or(80),
                preferences.movement_increment,
            )?
        }
    })
}

fn transfer_display(
    frame: WindowBounds,
    work: WorkArea,
    destination: WorkArea,
    scale: bool,
) -> WindowBounds {
    if scale {
        Region::capture(frame, work).bounds(destination, Gaps::default())
    } else {
        relative_move(frame, work, destination)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::management::command;

    #[test]
    fn undo_keeps_original_through_repeated_and_different_placements() {
        let work = WorkArea::new(-1200, 0, 1200, 800);
        let original = Placement {
            frame: WindowBounds::new(-1000, 50, 700, 700),
            work,
            state: false,
        };
        let half = command("left-half").unwrap().operation;
        let center = command("center").unwrap().operation;
        let preferences = Preferences {
            cycle_fractions: true,
            ..Default::default()
        };
        let mut history = DesktopHistory::new();
        let first = Placement {
            frame: desktop_bounds(half, original.frame, work, &[work], preferences, 0).unwrap(),
            ..original
        };
        history.record(1, original, first, half, 0);
        let cycle = history.cycle(&1, first, half);
        assert_eq!(cycle, 1);
        let second = Placement {
            frame: desktop_bounds(half, first.frame, work, &[work], preferences, cycle).unwrap(),
            ..original
        };
        assert_eq!(second.frame.width, 800);
        history.record(1, first, second, half, cycle);
        let third = Placement {
            frame: desktop_bounds(center, second.frame, work, &[work], preferences, 0).unwrap(),
            ..second
        };
        history.record(1, second, third, center, 0);
        assert_eq!(history.original(&1, third), Some(original));
        assert_eq!(history.original(&1, first), None);
        assert_eq!(history.original(&2, third), None);
    }
}
