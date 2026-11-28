#![allow(dead_code)] // A0 integration: the shell renders and keys this model; wiring lands with A0.
//! Window actions view model.
//!
//! A GPUI-free list model for the window picker: bounded rows, a query filter,
//! a selected index, the action list, and a truthful status line. Native work
//! stays in `ansa-platform-api::window`; this view never reaches into the
//! launcher shell or a native handle.

use super::FeatureView;
use ansa_platform_api::window::{
    WindowAction, WindowInfo, WindowOutcome, list_windows, perform_window_action,
};

pub(crate) const VIEW: FeatureView = FeatureView {
    id: "windows",
    title: "Window actions",
    record_kind: None,
    state: "Native window list, focus, minimize/maximize/restore and snapping are available; the shell mode is wired by A0",
    owner: "views/windows.rs",
};

/// One display row in the window picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowRow {
    /// Opaque id accepted by `perform_window_action`.
    pub(crate) id: u64,
    /// Bounded window title.
    pub(crate) title: String,
    /// Bounded application label.
    pub(crate) app: String,
    /// Stable state label (`normal`, `minimized`, ...).
    pub(crate) state: &'static str,
    /// Human-readable display label.
    pub(crate) display: String,
    /// Whether the window was focused at snapshot time.
    pub(crate) focused: bool,
}

impl WindowRow {
    fn from_info(info: &WindowInfo) -> Self {
        Self {
            id: info.id,
            title: if info.title.is_empty() {
                "(untitled)".to_owned()
            } else {
                info.title.clone()
            },
            app: info.app.clone(),
            state: info.state.label(),
            display: info
                .display
                .map(|display| format!("display {}", display.saturating_add(1)))
                .unwrap_or_else(|| "display unknown".to_owned()),
            focused: info.focused,
        }
    }

    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let query = query.to_ascii_lowercase();
        self.title.to_ascii_lowercase().contains(&query)
            || self.app.to_ascii_lowercase().contains(&query)
            || self.state.contains(&query)
            || self.display.contains(&query)
    }
}

/// The GPUI-free window picker state.
#[derive(Clone, Debug)]
pub(crate) struct WindowMode {
    all: Vec<WindowRow>,
    rows: Vec<WindowRow>,
    query: String,
    selected: usize,
    status: String,
}

impl WindowMode {
    /// Creates the mode and takes an initial native snapshot.
    pub(crate) fn open() -> Self {
        let mut mode = Self {
            all: Vec::new(),
            rows: Vec::new(),
            query: String::new(),
            selected: 0,
            status: "Enumerating windows...".to_owned(),
        };
        mode.refresh();
        mode
    }

    /// Re-enumerates windows, preserving the current query.
    pub(crate) fn refresh(&mut self) {
        match list_windows() {
            Ok(windows) => {
                self.all = windows.iter().map(WindowRow::from_info).collect();
                self.rebuild_rows();
                self.status = if self.all.is_empty() {
                    "No switchable windows were found".to_owned()
                } else {
                    format!(
                        "{} window{}",
                        self.all.len(),
                        if self.all.len() == 1 { "" } else { "s" }
                    )
                };
            }
            Err(error) => {
                self.all.clear();
                self.rows.clear();
                self.selected = 0;
                self.status = format!("Window list unavailable: {error}");
            }
        }
    }

    /// Applies a case-insensitive title/application/state/display filter.
    pub(crate) fn apply_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.rebuild_rows();
    }

    /// Returns the filtered rows.
    pub(crate) fn rows(&self) -> &[WindowRow] {
        &self.rows
    }

    /// Returns the current query.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Returns the selected row, if any.
    pub(crate) fn selected(&self) -> Option<&WindowRow> {
        self.rows.get(self.selected)
    }

    /// Moves the selection by `delta`, wrapping at both ends.
    pub(crate) fn select(&mut self, delta: i32) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.rows.len() as i64;
        let current = self.selected.min(self.rows.len() - 1) as i64;
        self.selected = (current + i64::from(delta)).rem_euclid(len) as usize;
    }

    /// Selects an absolute row index when it exists.
    pub(crate) fn select_index(&mut self, index: usize) {
        if index < self.rows.len() {
            self.selected = index;
        }
    }

    /// Returns the action list, in stable display order.
    pub(crate) fn actions(&self) -> &'static [WindowAction] {
        WindowAction::ALL
    }

    /// Performs `action` on the selected window.
    ///
    /// The status line records the observed outcome. A missing selection or a
    /// platform error returns `None` and records the error in the status line.
    pub(crate) fn activate(&mut self, action: WindowAction) -> Option<WindowOutcome> {
        let (id, title) = {
            let row = self.selected()?;
            (row.id, row.title.clone())
        };
        match perform_window_action(id, action) {
            Ok(outcome) => {
                self.status = format!("{} on {title}: {outcome}", action.label());
                Some(outcome)
            }
            Err(error) => {
                self.status = format!("{} on {title} failed: {error}", action.label());
                None
            }
        }
    }

    /// Adds a shell-level note to the status line (for example a key hint).
    pub(crate) fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Returns the current status line.
    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    /// Returns how many windows matched the current query.
    pub(crate) fn visible_len(&self) -> usize {
        self.rows.len()
    }

    fn rebuild_rows(&mut self) {
        self.rows = self
            .all
            .iter()
            .filter(|row| row.matches(&self.query))
            .cloned()
            .collect();
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ansa_platform_api::window::WindowState;

    fn row(id: u64, title: &str, app: &str) -> WindowRow {
        WindowRow {
            id,
            title: title.to_owned(),
            app: app.to_owned(),
            state: WindowState::Normal.label(),
            display: "display 1".to_owned(),
            focused: false,
        }
    }

    #[test]
    fn query_filters_title_app_and_state() {
        let mut mode = WindowMode {
            all: vec![row(1, "Notes", "editor"), row(2, "Terminal", "shell")],
            rows: Vec::new(),
            query: String::new(),
            selected: 0,
            status: String::new(),
        };
        mode.rebuild_rows();
        assert_eq!(mode.rows().len(), 2);
        mode.apply_query("term");
        assert_eq!(mode.rows().len(), 1);
        assert_eq!(mode.rows()[0].id, 2);
        mode.apply_query("EDITOR");
        assert_eq!(mode.rows().len(), 1);
        mode.apply_query("normal");
        assert_eq!(mode.rows().len(), 2);
        mode.apply_query("missing");
        assert!(mode.rows().is_empty());
        assert!(mode.selected().is_none());
    }

    #[test]
    fn selection_wraps_and_survives_filtering() {
        let mut mode = WindowMode {
            all: vec![row(1, "A", "app"), row(2, "B", "app"), row(3, "C", "app")],
            rows: Vec::new(),
            query: String::new(),
            selected: 0,
            status: String::new(),
        };
        mode.rebuild_rows();
        mode.select(-1);
        assert_eq!(mode.selected().map(|row| row.id), Some(3));
        mode.select(1);
        assert_eq!(mode.selected().map(|row| row.id), Some(1));
        mode.select_index(2);
        assert_eq!(mode.selected().map(|row| row.id), Some(3));
        mode.apply_query("zzz");
        assert_eq!(mode.selected, 0);
    }

    #[test]
    fn the_action_list_covers_every_contract_action() {
        let mode = WindowMode {
            all: Vec::new(),
            rows: Vec::new(),
            query: String::new(),
            selected: 0,
            status: String::new(),
        };
        assert_eq!(mode.actions().len(), 11);
        assert!(mode.actions().contains(&WindowAction::Focus));
        assert!(mode.actions().contains(&WindowAction::NextDisplay));
        assert!(mode.actions().contains(&WindowAction::Restore));
    }
}
