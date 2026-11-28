//! Clipboard history list model (GPUI-free).
//!
//! Owns the clipboard list surface only. Capture, sealing, search ranking and
//! insertion stay in `ansa-clipboard`; paste must go through `PasteTarget` so a
//! snippet and a history row cannot diverge. History is sealed through the
//! vault, not the generic unencrypted record namespace.
//!
//! This module is a projection: A0 fills [`ClipboardRow`] values from
//! `ansa_clipboard::ClipboardMatch`, renders them, executes the returned
//! [`ClipboardAction`] against `ClipboardService` and then replaces the rows.
//! It does not read storage, the vault, the clipboard or a native host.
#![allow(dead_code)] // A0 integration: the shell does not render this mode yet; remove once wired.

use std::fmt;

use super::FeatureView;

pub(crate) const VIEW: FeatureView = FeatureView {
    id: "clipboard",
    title: "Clipboard history",
    record_kind: None,
    state: "Searchable list model with row selection and Copy/Insert/Pin/Delete/Clear/Pause/Private actions; capture polling and native paste are wired by A0 through ansa-clipboard and ansa-platform-api",
    owner: "views/clipboard.rs",
};

/// One display row projected from a clipboard item or search match.
///
/// `preview` is plaintext for display. `Debug` prints its length, never its
/// content.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClipboardRow {
    /// Clipboard item identifier.
    pub(crate) id: u64,
    /// Bounded decrypted preview.
    pub(crate) preview: String,
    /// Sanitized source application, when known.
    pub(crate) source: Option<String>,
    /// Format label such as `text` or `file-list`.
    pub(crate) format: String,
    /// Shape summary such as `42 characters`.
    pub(crate) summary: String,
    /// Whether the row is pinned against automatic eviction.
    pub(crate) pinned: bool,
    /// Capture time in seconds, used for recency ordering.
    pub(crate) captured_at: u64,
}

impl fmt::Debug for ClipboardRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardRow")
            .field("id", &self.id)
            .field("preview_chars", &self.preview.chars().count())
            .field("source", &self.source)
            .field("format", &self.format)
            .field("pinned", &self.pinned)
            .field("captured_at", &self.captured_at)
            .finish()
    }
}

/// A user action the shell should execute against `ClipboardService` or the
/// shared insertion host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardAction {
    /// Put the row on the clipboard only.
    Copy {
        /// Selected item.
        id: u64,
    },
    /// Paste through the checked transaction, falling back to a copy.
    Insert {
        /// Selected item.
        id: u64,
    },
    /// Pin or unpin the row.
    Pin {
        /// Selected item.
        id: u64,
        /// Desired pinned state.
        pinned: bool,
    },
    /// Delete the row and its sealed payload.
    Delete {
        /// Selected item.
        id: u64,
    },
    /// Delete every row, including pinned rows.
    Clear,
    /// Pause or resume capture.
    Pause {
        /// Desired paused state.
        paused: bool,
    },
    /// Enable or disable private mode.
    Private {
        /// Desired private-mode state.
        private: bool,
    },
}

/// Non-sensitive status line state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClipboardStatus {
    /// Rows are available.
    Idle,
    /// No rows match the current query (or history is empty).
    Empty,
    /// The store is locked.
    Locked,
    /// Capture is paused.
    Paused,
    /// Private mode is on; search results are gated.
    Private,
    /// A short, non-sensitive message from the shell.
    Message(String),
}

/// GPUI-free clipboard list state.
pub(crate) struct ClipboardMode {
    rows: Vec<ClipboardRow>,
    visible: Vec<usize>,
    query: String,
    selected: usize,
    paused: bool,
    private: bool,
    locked: bool,
    status: ClipboardStatus,
}

impl fmt::Debug for ClipboardMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardMode")
            .field("rows", &self.rows)
            .field("visible", &self.visible.len())
            .field("selected", &self.selected)
            .field("paused", &self.paused)
            .field("private", &self.private)
            .field("locked", &self.locked)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl ClipboardMode {
    /// Build a mode from rows already projected by A0.
    pub(crate) fn open(rows: Vec<ClipboardRow>) -> Self {
        let mut mode = Self {
            rows,
            visible: Vec::new(),
            query: String::new(),
            selected: 0,
            paused: false,
            private: false,
            locked: false,
            status: ClipboardStatus::Idle,
        };
        mode.recompute_visible();
        mode
    }

    /// Replace the rows after a service refresh or search.
    pub(crate) fn set_rows(&mut self, rows: Vec<ClipboardRow>) {
        self.rows = rows;
        self.recompute_visible();
    }

    /// Rows currently kept by the model, before the display filter.
    pub(crate) fn rows(&self) -> &[ClipboardRow] {
        &self.rows
    }

    /// Rows that survive the current local display filter.
    pub(crate) fn visible_rows(&self) -> impl Iterator<Item = &ClipboardRow> + '_ {
        self.visible
            .iter()
            .filter_map(|index| self.rows.get(*index))
    }

    /// Number of rows after the display filter.
    pub(crate) fn visible_len(&self) -> usize {
        self.visible.len()
    }

    /// One visible row by display index.
    pub(crate) fn row(&self, visible_index: usize) -> Option<&ClipboardRow> {
        self.visible
            .get(visible_index)
            .and_then(|index| self.rows.get(*index))
    }

    /// Current local display query.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Apply a local display filter over rows already fetched from the service.
    ///
    /// This is intentionally a simple substring filter for rendering only.
    /// Authoritative ranked search, decryption bounds and privacy gating belong
    /// to `ansa_clipboard::ClipboardService::search`; A0 should call that first
    /// and then pass the resulting rows here.
    pub(crate) fn apply_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.recompute_visible();
    }

    /// Update session flags observed from `ClipboardService::state`.
    pub(crate) fn set_session(&mut self, locked: bool, paused: bool, private: bool) {
        self.locked = locked;
        self.paused = paused;
        self.private = private;
        self.refresh_status();
    }

    /// Set a shell-supplied status line.
    pub(crate) fn set_status(&mut self, status: ClipboardStatus) {
        self.status = status;
    }

    /// Current status line state.
    pub(crate) fn status(&self) -> &ClipboardStatus {
        &self.status
    }

    /// Selected visible index, or `None` when no row is visible.
    pub(crate) fn selected_index(&self) -> Option<usize> {
        (!self.visible.is_empty()).then_some(self.selected)
    }

    /// Selected row, if any.
    pub(crate) fn selected(&self) -> Option<&ClipboardRow> {
        self.row(self.selected)
    }

    /// Move the selection by `delta`, clamped to the visible rows.
    pub(crate) fn select(&mut self, delta: i32) {
        let len = self.visible.len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let current = self.selected.min(len - 1) as i64;
        let next = (current + i64::from(delta)).clamp(0, (len - 1) as i64);
        self.selected = next as usize;
    }

    /// Select the first visible row.
    pub(crate) fn select_first(&mut self) {
        self.selected = 0;
    }

    /// Select an absolute visible index for mouse/keyboard hit-testing.
    pub(crate) fn select_index(&mut self, index: usize) {
        if index < self.visible.len() {
            self.selected = index;
        }
    }

    /// Primary activation: paste the selected row through the checked
    /// transaction (which always copies first).
    pub(crate) fn activate(&mut self) -> Option<ClipboardAction> {
        self.selected()
            .map(|row| ClipboardAction::Insert { id: row.id })
    }

    /// Copy-only action for the selected row.
    pub(crate) fn copy_selected(&mut self) -> Option<ClipboardAction> {
        self.selected()
            .map(|row| ClipboardAction::Copy { id: row.id })
    }

    /// Pin/unpin the selected row. The model does not mutate the row; A0
    /// applies the action and refreshes from the service.
    pub(crate) fn toggle_pin(&mut self) -> Option<ClipboardAction> {
        self.selected().map(|row| ClipboardAction::Pin {
            id: row.id,
            pinned: !row.pinned,
        })
    }

    /// Delete the selected row. A0 applies the action and refreshes.
    pub(crate) fn delete_selected(&mut self) -> Option<ClipboardAction> {
        self.selected()
            .map(|row| ClipboardAction::Delete { id: row.id })
    }

    /// Explicit clear-all action.
    pub(crate) fn clear(&mut self) -> ClipboardAction {
        ClipboardAction::Clear
    }

    /// Toggle pause and report the desired state.
    pub(crate) fn toggle_pause(&mut self) -> ClipboardAction {
        self.paused = !self.paused;
        self.refresh_status();
        ClipboardAction::Pause {
            paused: self.paused,
        }
    }

    /// Toggle private mode and report the desired state.
    pub(crate) fn toggle_private(&mut self) -> ClipboardAction {
        self.private = !self.private;
        self.refresh_status();
        ClipboardAction::Private {
            private: self.private,
        }
    }

    fn recompute_visible(&mut self) {
        let bounded: String = self.query.chars().take(128).collect();
        let query = normalize(&bounded);
        self.visible.clear();
        if query.is_empty() {
            self.visible.extend(0..self.rows.len());
        } else {
            for (index, row) in self.rows.iter().enumerate() {
                let preview = normalize(&row.preview);
                let source = row.source.as_deref().map_or_else(String::new, normalize);
                let format = normalize(&row.format);
                let summary = normalize(&row.summary);
                if preview.contains(&query)
                    || source.contains(&query)
                    || format.contains(&query)
                    || summary.contains(&query)
                {
                    self.visible.push(index);
                }
            }
        }
        if self.visible.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.visible.len() {
            self.selected = self.visible.len() - 1;
        }
        self.refresh_status();
    }

    fn refresh_status(&mut self) {
        self.status = if self.locked {
            ClipboardStatus::Locked
        } else if self.private {
            ClipboardStatus::Private
        } else if self.paused {
            ClipboardStatus::Paused
        } else if self.visible.is_empty() {
            ClipboardStatus::Empty
        } else {
            ClipboardStatus::Idle
        };
    }
}

/// Lowercase and collapse whitespace/separators for the display filter.
fn normalize(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut pending_space = false;
    for character in input.chars().flat_map(char::to_lowercase) {
        if character.is_whitespace()
            || matches!(character, '-' | '_' | '.' | '/' | '\\' | ':' | ',' | ';')
        {
            if !output.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            output.push(character);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: u64, preview: &str, pinned: bool, captured_at: u64) -> ClipboardRow {
        ClipboardRow {
            id,
            preview: preview.to_owned(),
            source: None,
            format: "text".to_owned(),
            summary: format!("{} characters", preview.chars().count()),
            pinned,
            captured_at,
        }
    }

    #[test]
    fn query_filters_rows_and_clamps_the_selection() {
        let mut mode = ClipboardMode::open(vec![
            row(1, "alpha one", false, 1),
            row(2, "beta two", false, 2),
            row(3, "alpha three", false, 3),
        ]);
        assert_eq!(mode.visible_len(), 3);
        mode.select(2);
        assert_eq!(mode.selected_index(), Some(2));

        mode.apply_query("alpha");
        assert_eq!(mode.visible_len(), 2);
        assert_eq!(mode.selected_index(), Some(1));
        assert_eq!(mode.selected().map(|row| row.id), Some(3));

        mode.apply_query("missing");
        assert_eq!(mode.visible_len(), 0);
        assert_eq!(mode.selected_index(), None);
        assert_eq!(mode.status(), &ClipboardStatus::Empty);
    }

    #[test]
    fn actions_target_the_selected_row() {
        let mut mode = ClipboardMode::open(vec![row(7, "selected", false, 1)]);
        assert_eq!(mode.activate(), Some(ClipboardAction::Insert { id: 7 }));
        assert_eq!(mode.copy_selected(), Some(ClipboardAction::Copy { id: 7 }));
        assert_eq!(
            mode.toggle_pin(),
            Some(ClipboardAction::Pin {
                id: 7,
                pinned: true
            })
        );
        assert_eq!(
            mode.delete_selected(),
            Some(ClipboardAction::Delete { id: 7 })
        );
        assert_eq!(mode.clear(), ClipboardAction::Clear);
    }

    #[test]
    fn toggles_report_the_desired_session_state() {
        let mut mode = ClipboardMode::open(vec![row(1, "one", false, 1)]);
        assert_eq!(mode.toggle_pause(), ClipboardAction::Pause { paused: true });
        assert_eq!(mode.status(), &ClipboardStatus::Paused);
        assert_eq!(
            mode.toggle_private(),
            ClipboardAction::Private { private: true }
        );
        assert_eq!(mode.status(), &ClipboardStatus::Private);
        mode.set_session(false, false, false);
        assert_eq!(mode.status(), &ClipboardStatus::Idle);
    }

    #[test]
    fn debug_output_does_not_print_the_preview_body() {
        let mode = ClipboardMode::open(vec![row(1, "secret preview sentinel", false, 1)]);
        assert!(!format!("{mode:?}").contains("secret preview sentinel"));
    }
}
