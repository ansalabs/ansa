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

use ansa_snippets::PlaceholderContext;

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
/// Classification used by the clipboard surface and its type filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardKind {
    /// Plain text.
    Text,
    /// Text whose first line is an HTTP(S) URL.
    Link,
    /// Image content; capture is not implemented yet.
    Image,
}

impl ClipboardKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Link => "Link",
            Self::Image => "Image",
        }
    }

    /// Detects a link from a preview's first line.
    pub(crate) fn from_text(preview: &str) -> Self {
        let first = preview.lines().next().unwrap_or_default().trim();
        let lower = first.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            Self::Link
        } else {
            Self::Text
        }
    }
}

/// One value in the “All Types” filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ClipboardTypeFilter {
    /// Every kind.
    #[default]
    All,
    /// Plain text only.
    Text,
    /// Links only.
    Link,
    /// Images only.
    Image,
}

impl ClipboardTypeFilter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "All Types",
            Self::Text => "Text",
            Self::Link => "Link",
            Self::Image => "Image",
        }
    }

    pub(crate) fn matches(self, kind: ClipboardKind) -> bool {
        match self {
            Self::All => true,
            Self::Text => kind == ClipboardKind::Text,
            Self::Link => kind == ClipboardKind::Link,
            Self::Image => kind == ClipboardKind::Image,
        }
    }

    /// Next filter in menu order.
    pub(crate) fn next(self) -> Self {
        match self {
            Self::All => Self::Text,
            Self::Text => Self::Link,
            Self::Link => Self::Image,
            Self::Image => Self::All,
        }
    }
}

/// State of the network-backed link preview.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum LinkPreviewStatus {
    /// A bounded fetch is running.
    Loading,
    /// Metadata and optional images were fetched.
    Ready,
    /// The fetch failed; the string is display-safe.
    Failed(String),
}

impl fmt::Debug for LinkPreviewStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loading => formatter.write_str("Loading"),
            Self::Ready => formatter.write_str("Ready"),
            Self::Failed(reason) => formatter.debug_tuple("Failed").field(reason).finish(),
        }
    }
}

/// Fetched link metadata plus bounded PNG preview images.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LinkPreview {
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) site_name: Option<String>,
    pub(crate) image: Option<crate::link_preview::PreviewImage>,
    pub(crate) favicon: Option<crate::link_preview::PreviewImage>,
    pub(crate) status: LinkPreviewStatus,
    pub(crate) retry_after: Option<std::time::Instant>,
}

impl fmt::Debug for LinkPreview {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LinkPreview")
            .field("title", &self.title)
            .field(
                "description_chars",
                &self.description.as_ref().map(String::len),
            )
            .field("site_name", &self.site_name)
            .field("has_image", &self.image.is_some())
            .field("has_favicon", &self.favicon.is_some())
            .field("status", &self.status)
            .finish()
    }
}

impl LinkPreview {
    pub(crate) fn loading() -> Self {
        Self {
            title: None,
            description: None,
            site_name: None,
            image: None,
            favicon: None,
            status: LinkPreviewStatus::Loading,
            retry_after: None,
        }
    }

    pub(crate) fn failed(reason: impl Into<String>) -> Self {
        Self {
            status: LinkPreviewStatus::Failed(reason.into()),
            retry_after: Some(std::time::Instant::now() + std::time::Duration::from_secs(10)),
            ..Self::loading()
        }
    }
}

/// Full selected-item projection, loaded only when the selection changes.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClipboardPreview {
    /// Item classification.
    pub(crate) kind: ClipboardKind,
    /// Bounded full text or URL.
    pub(crate) text: String,
    /// Exact character count from metadata when available.
    pub(crate) characters: usize,
    /// Word count over the loaded text.
    pub(crate) words: usize,
    /// Image dimensions when known.
    pub(crate) dimensions: Option<(u32, u32)>,
    /// Full URL for link rows.
    pub(crate) url: Option<String>,
    /// Whether the displayed text was capped.
    pub(crate) truncated: bool,
    /// Source application, when known.
    pub(crate) source: Option<ansa_clipboard::SourceApp>,
    /// Timestamps of copies made in the source app.
    pub(crate) first_copied_at: u64,
    pub(crate) last_copied_at: u64,
    /// Copies of this same history item.
    pub(crate) copy_count: u64,
    /// Whether the item is pinned.
    pub(crate) pinned: bool,
    /// Network-backed preview for link rows.
    pub(crate) link: Option<LinkPreview>,
    /// Display-only thumbnail for image rows.
    pub(crate) image: ImagePreview,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ImagePreview {
    Pending,
    Ready(std::sync::Arc<gpui::RenderImage>),
    Unavailable,
}

impl fmt::Debug for ClipboardPreview {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardPreview")
            .field("kind", &self.kind)
            .field("text_chars", &self.text.chars().count())
            .field("characters", &self.characters)
            .field("words", &self.words)
            .field("dimensions", &self.dimensions)
            .field("truncated", &self.truncated)
            .field("source", &self.source)
            .field("last_copied_at", &self.last_copied_at)
            .field("link", &self.link)
            .field("has_image", &matches!(self.image, ImagePreview::Ready(_)))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClipboardRow {
    /// Clipboard item identifier.
    pub(crate) id: u64,
    /// Bounded decrypted preview.
    pub(crate) preview: String,
    /// Single-line list label.
    pub(crate) label: String,
    /// Row classification.
    pub(crate) kind: ClipboardKind,
    /// Sanitized source application, when known.
    pub(crate) source: Option<ansa_clipboard::SourceApp>,
    /// Format label such as `text` or `file-list`.
    pub(crate) format: String,
    /// Shape summary such as `42 characters`.
    pub(crate) summary: String,
    /// Exact text character count from metadata, when known.
    pub(crate) characters: Option<usize>,
    /// Image dimensions, when known.
    pub(crate) dimensions: Option<(u32, u32)>,
    /// Full URL for link rows.
    pub(crate) url: Option<String>,
    /// Whether the row is pinned against automatic eviction.
    pub(crate) pinned: bool,
    /// Capture time in seconds, used for recency ordering.
    pub(crate) captured_at: u64,
    /// Timestamps of copies made in the source app.
    pub(crate) first_copied_at: u64,
    pub(crate) last_copied_at: u64,
    /// Copies of this same history item.
    pub(crate) copy_count: u64,
}

impl fmt::Debug for ClipboardRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardRow")
            .field("id", &self.id)
            .field("preview_chars", &self.preview.chars().count())
            .field("source", &self.source)
            .field("format", &self.format)
            .field("kind", &self.kind)
            .field("pinned", &self.pinned)
            .field("captured_at", &self.captured_at)
            .finish()
    }
}

fn utc_date(epoch_seconds: u64) -> String {
    PlaceholderContext::new(epoch_seconds).date()
}

fn utc_time(epoch_seconds: u64) -> String {
    PlaceholderContext::new(epoch_seconds).time()
}

/// Day bucket label used by the history list and copied-time row.
pub(crate) fn day_label(captured_at: u64, now: u64) -> String {
    let date = utc_date(captured_at);
    if date == utc_date(now) {
        "Today".to_owned()
    } else if date == utc_date(now.saturating_sub(86_400)) {
        "Yesterday".to_owned()
    } else {
        date
    }
}

/// Compact copied time for the Information panel.
pub(crate) fn copied_label(captured_at: u64, now: u64) -> String {
    let day = day_label(captured_at, now);
    format!("{day}, {}", utc_time(captured_at))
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
    /// Copy the selected item and dismiss the launcher on success.
    CopyAndClose {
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
    type_filter: ClipboardTypeFilter,
    preview: Option<Box<ClipboardPreview>>,
    now: u64,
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
            .field("type_filter", &self.type_filter)
            .field("has_preview", &self.preview.is_some())
            .field("now", &self.now)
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
            type_filter: ClipboardTypeFilter::All,
            preview: None,
            now: 0,
        };
        mode.recompute_visible();
        mode
    }

    /// Replace the rows after a service refresh or search, keeping the selected
    /// identity when it still exists.
    pub(crate) fn set_rows(&mut self, rows: Vec<ClipboardRow>) {
        let selected_id = self.selected().map(|row| row.id);
        self.rows = rows;
        self.recompute_visible();
        if let Some(id) = selected_id
            && let Some(index) = self
                .visible
                .iter()
                .position(|index| self.rows.get(*index).is_some_and(|row| row.id == id))
        {
            self.selected = index;
        }
    }

    /// Set the UTC “now” used by day grouping and copied-time labels.
    pub(crate) fn set_now(&mut self, now: u64) {
        self.now = now;
    }

    /// Current UTC “now”.
    pub(crate) fn now(&self) -> u64 {
        self.now
    }

    /// Current type filter.
    pub(crate) fn type_filter(&self) -> ClipboardTypeFilter {
        self.type_filter
    }

    /// Change the type filter and reset selection to the first match.
    pub(crate) fn set_type_filter(&mut self, filter: ClipboardTypeFilter) {
        self.type_filter = filter;
        self.selected = 0;
        self.recompute_visible();
    }

    /// Cycle the type filter (keyboard fallback for the dropdown).
    pub(crate) fn cycle_type_filter(&mut self) {
        self.set_type_filter(self.type_filter.next());
    }

    /// Full selected-item preview, when loaded by A0.
    pub(crate) fn preview(&self) -> Option<&ClipboardPreview> {
        self.preview.as_deref()
    }

    pub(crate) fn preview_mut(&mut self) -> Option<&mut ClipboardPreview> {
        self.preview.as_deref_mut()
    }

    /// Replace the selected-item preview.
    pub(crate) fn set_preview(&mut self, preview: Option<ClipboardPreview>) {
        self.preview = preview.map(Box::new);
    }

    /// Day label for a row at the current UTC time.
    pub(crate) fn day_label(&self, captured_at: u64) -> String {
        day_label(captured_at, self.now)
    }

    /// Copied-time label for a row at the current UTC time.
    pub(crate) fn copied_label(&self, captured_at: u64) -> String {
        copied_label(captured_at, self.now)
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

    /// Primary activation: copy the selected row and close.
    pub(crate) fn activate(&mut self) -> Option<ClipboardAction> {
        self.selected()
            .map(|row| ClipboardAction::CopyAndClose { id: row.id })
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
        for (index, row) in self.rows.iter().enumerate() {
            if !self.type_filter.matches(row.kind) {
                continue;
            }
            if query.is_empty() {
                self.visible.push(index);
                continue;
            }
            let preview = normalize(&row.preview);
            let label = normalize(&row.label);
            let source = row
                .source
                .as_ref()
                .map_or_else(String::new, |source| normalize(source.name()));
            let format = normalize(&row.format);
            let summary = normalize(&row.summary);
            if preview.contains(&query)
                || label.contains(&query)
                || source.contains(&query)
                || format.contains(&query)
                || summary.contains(&query)
            {
                self.visible.push(index);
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
        let kind = ClipboardKind::from_text(preview);
        ClipboardRow {
            id,
            preview: preview.to_owned(),
            label: preview.lines().next().unwrap_or_default().to_owned(),
            kind,
            source: None,
            format: "text".to_owned(),
            summary: format!("{} characters", preview.chars().count()),
            characters: Some(preview.chars().count()),
            dimensions: None,
            url: (kind == ClipboardKind::Link)
                .then(|| preview.lines().next().unwrap_or_default().to_owned()),
            pinned,
            captured_at,
            first_copied_at: captured_at,
            last_copied_at: captured_at,
            copy_count: 1,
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
        assert_eq!(
            mode.activate(),
            Some(ClipboardAction::CopyAndClose { id: 7 })
        );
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
    fn type_filter_narrows_visible_rows_and_keeps_selection_valid() {
        let mut mode = ClipboardMode::open(vec![
            row(1, "plain text", false, 1),
            row(2, "https://example.test/docs", false, 2),
        ]);
        assert_eq!(mode.visible_len(), 2);
        mode.set_type_filter(ClipboardTypeFilter::Link);
        assert_eq!(mode.visible_len(), 1);
        assert_eq!(mode.selected().map(|row| row.id), Some(2));
        mode.set_type_filter(ClipboardTypeFilter::Image);
        assert_eq!(mode.visible_len(), 0);
        assert!(mode.selected().is_none());
        mode.cycle_type_filter();
        assert_eq!(mode.type_filter(), ClipboardTypeFilter::All);
    }

    #[test]
    fn link_rows_are_detected_from_the_first_line() {
        assert_eq!(
            ClipboardKind::from_text("https://example.test/docs\nmore"),
            ClipboardKind::Link
        );
        assert_eq!(
            ClipboardKind::from_text("HTTP://EXAMPLE.TEST"),
            ClipboardKind::Link
        );
        assert_eq!(
            ClipboardKind::from_text("not a link https://example.test"),
            ClipboardKind::Text
        );
    }

    #[test]
    fn day_labels_are_utc_and_cover_today_yesterday() {
        let now = 100 * 86_400 + 12 * 3_600;
        assert_eq!(day_label(now, now), "Today");
        assert_eq!(day_label(now - 86_400, now), "Yesterday");
        assert_eq!(copied_label(now, now), "Today, 12:00:00");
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
