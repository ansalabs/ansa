//! Snippets view model — GPUI-free.
//!
//! A0 integration: this module is not yet rendered by the shell. The top-level
//! `#![allow(dead_code)]` exists because `views/mod.rs` only reads [`VIEW`].
//! Remove both once A0 wires [`SnippetMode`] into the shell.
//!
//! The model holds plain snippet data only. It does not import `ansa-snippets`,
//! read storage or call the clipboard: A0 maps persisted `feature.snippet`
//! records into [`SnippetRow`] values, renders [`SnippetMode::rows`], and hands
//! [`SnippetIntent`] values to the snippet library and insertion service.
//!
//! Query matching here is a small deterministic substring filter for the picker;
//! authoritative ranking stays in `ansa_snippets::SnippetLibrary::search`.

#![allow(dead_code)]

use super::FeatureView;
use ansa_alpha::SNIPPET_RECORD_KIND;

pub(crate) const VIEW: FeatureView = FeatureView {
    id: "snippets",
    title: "Snippets",
    record_kind: Some(SNIPPET_RECORD_KIND),
    state: "Snippet model ready (CRUD, placeholders, checked insertion); shell rendering awaits A0",
    owner: "views/snippets.rs",
};

/// One renderable snippet row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnippetRow {
    /// Stable snippet identity (`<32 lowercase hex>`).
    pub(crate) id: String,
    /// Display name.
    pub(crate) name: String,
    /// Optional trigger keyword.
    pub(crate) keyword: Option<String>,
    /// Tags supplied by the snippet.
    pub(crate) tags: Vec<String>,
    /// Full body, kept so editing can prefill the draft.
    pub(crate) body: String,
    /// First non-empty line, bounded for display.
    pub(crate) preview: String,
}

impl SnippetRow {
    /// Builds a row and derives a bounded single-line preview.
    pub(crate) fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        keyword: Option<String>,
        tags: Vec<String>,
        body: impl Into<String>,
    ) -> Self {
        let body = body.into();
        let preview = preview_of(&body);
        Self {
            id: id.into(),
            name: name.into(),
            keyword,
            tags,
            body,
            preview,
        }
    }
}

/// Editor fields for creating or updating a snippet.
///
/// `tags` is the comma-separated text shown in the editor; [`SnippetDraft::tag_list`]
/// converts it to trimmed, non-empty tag values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SnippetDraft {
    /// Display name.
    pub(crate) name: String,
    /// Trigger keyword.
    pub(crate) keyword: String,
    /// Body text.
    pub(crate) body: String,
    /// Comma-separated tags.
    pub(crate) tags: String,
}

impl SnippetDraft {
    /// Parses the comma-separated tag field.
    pub(crate) fn tag_list(&self) -> Vec<String> {
        self.tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// True when the required name and body fields are non-blank.
    pub(crate) fn is_complete(&self) -> bool {
        !self.name.trim().is_empty() && !self.body.trim().is_empty()
    }
}

/// A user action offered by the snippet surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnippetAction {
    /// Create a snippet from the current draft.
    Create,
    /// Replace the selected snippet with the current draft.
    Update,
    /// Delete the selected snippet.
    Delete,
    /// Copy the selected snippet after placeholder expansion.
    Copy,
    /// Insert the selected snippet through the checked paste transaction.
    Insert,
}

/// A validated request for A0 to execute against `ansa-snippets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SnippetIntent {
    /// Create from this draft.
    Create(SnippetDraft),
    /// Update the identified snippet from this draft.
    Update {
        /// Target identity.
        id: String,
        /// New content.
        draft: SnippetDraft,
    },
    /// Delete the identified snippet.
    Delete {
        /// Target identity.
        id: String,
    },
    /// Copy the identified snippet.
    Copy {
        /// Target identity.
        id: String,
    },
    /// Insert the identified snippet.
    Insert {
        /// Target identity.
        id: String,
    },
}

/// Picker state: rows, query, selection, editor draft and a truthful status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnippetMode {
    all: Vec<SnippetRow>,
    rows: Vec<SnippetRow>,
    query: String,
    selected: usize,
    draft: SnippetDraft,
    status: String,
}

impl SnippetMode {
    /// Creates a mode from the caller's persisted rows.
    pub(crate) fn open(rows: Vec<SnippetRow>) -> Self {
        let mut all = rows;
        sort_rows(&mut all);
        let status = format!("{} snippet(s) available", all.len());
        let filtered = all.clone();
        Self {
            all,
            rows: filtered,
            query: String::new(),
            selected: 0,
            draft: SnippetDraft::default(),
            status,
        }
    }

    /// Replaces the backing rows after a create/update/delete, keeping the
    /// current query and clamping the selection.
    pub(crate) fn refresh(&mut self, rows: Vec<SnippetRow>) {
        let selected_id = self.selected_row().map(|row| row.id.clone());
        self.all = rows;
        sort_rows(&mut self.all);
        self.rows = filtered_rows(&self.all, &self.query);
        if let Some(id) = selected_id
            && let Some(index) = self.rows.iter().position(|row| row.id == id)
        {
            self.selected = index;
        }
        self.clamp_selection();
        self.status = format!("{} snippet(s) available", self.all.len());
    }

    /// Applies a display filter. Empty queries show every row in sorted order.
    pub(crate) fn apply_query(&mut self, query: &str) {
        self.query = query.to_owned();
        self.rows = filtered_rows(&self.all, &self.query);
        self.selected = 0;
        self.status = format!("{} match(es)", self.rows.len());
    }

    /// The filtered rows, sorted by normalized name then identity.
    pub(crate) fn rows(&self) -> &[SnippetRow] {
        &self.rows
    }

    /// Every row, ignoring the query.
    pub(crate) fn all_rows(&self) -> &[SnippetRow] {
        &self.all
    }

    /// Current query text.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Current selection index within [`SnippetMode::rows`].
    pub(crate) fn selected(&self) -> usize {
        self.selected
    }

    /// The selected row, if the filter is non-empty.
    pub(crate) fn selected_row(&self) -> Option<&SnippetRow> {
        self.rows.get(self.selected)
    }

    /// Selects an absolute row index when it exists.
    pub(crate) fn select_index(&mut self, index: usize) {
        if index < self.rows.len() {
            self.selected = index;
        }
    }

    /// Moves the selection by `delta`, clamping at both ends.
    pub(crate) fn select(&mut self, delta: i32) {
        if self.rows.is_empty() {
            self.selected = 0;
            return;
        }
        let last = self.rows.len() - 1;
        let next = (self.selected as i64 + i64::from(delta)).clamp(0, last as i64);
        self.selected = next as usize;
    }

    /// The current editor draft.
    pub(crate) fn draft(&self) -> &SnippetDraft {
        &self.draft
    }

    /// Mutable editor draft for text input.
    pub(crate) fn draft_mut(&mut self) -> &mut SnippetDraft {
        &mut self.draft
    }

    /// Clears every editor field.
    pub(crate) fn clear_draft(&mut self) {
        self.draft = SnippetDraft::default();
        self.status = "Draft cleared".to_owned();
    }

    /// Loads the selected row into the editor.
    ///
    /// Returns `false` and sets a status line when nothing is selected.
    pub(crate) fn begin_edit_selected(&mut self) -> bool {
        let Some(row) = self.selected_row().cloned() else {
            self.status = "Select a snippet first".to_owned();
            return false;
        };
        self.draft = SnippetDraft {
            name: row.name,
            keyword: row.keyword.unwrap_or_default(),
            body: row.body,
            tags: row.tags.join(", "),
        };
        self.status = "Editing selected snippet".to_owned();
        true
    }

    /// The Insert action, the default activation for a picker row.
    pub(crate) fn activate(&mut self) -> Option<SnippetIntent> {
        self.dispatch(SnippetAction::Insert)
    }

    /// Validates an action against the current selection/draft and produces a
    /// plain intent for A0. On failure the status line explains why and no
    /// intent is returned.
    pub(crate) fn dispatch(&mut self, action: SnippetAction) -> Option<SnippetIntent> {
        match action {
            SnippetAction::Create => {
                if !self.draft.is_complete() {
                    self.status = "A snippet name and body are required".to_owned();
                    return None;
                }
                self.status = "Creating snippet…".to_owned();
                Some(SnippetIntent::Create(self.draft.clone()))
            }
            SnippetAction::Update => {
                let row = self.take_selected()?;
                if !self.draft.is_complete() {
                    self.status = "A snippet name and body are required".to_owned();
                    return None;
                }
                self.status = format!("Updating {:?}", row.name);
                Some(SnippetIntent::Update {
                    id: row.id,
                    draft: self.draft.clone(),
                })
            }
            SnippetAction::Delete => {
                let row = self.take_selected()?;
                self.status = format!("Deleting {:?}", row.name);
                Some(SnippetIntent::Delete { id: row.id })
            }
            SnippetAction::Copy => {
                let row = self.take_selected()?;
                self.status = format!("Copying {:?}", row.name);
                Some(SnippetIntent::Copy { id: row.id })
            }
            SnippetAction::Insert => {
                let row = self.take_selected()?;
                self.status = format!("Inserting {:?}", row.name);
                Some(SnippetIntent::Insert { id: row.id })
            }
        }
    }

    /// Truthful one-line status for the shell footer.
    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    /// Replace the shell-supplied status line.
    pub(crate) fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    fn take_selected(&mut self) -> Option<SnippetRow> {
        match self.selected_row().cloned() {
            Some(row) => Some(row),
            None => {
                self.status = "Select a snippet first".to_owned();
                None
            }
        }
    }

    fn clamp_selection(&mut self) {
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
    }
}

fn sort_rows(rows: &mut [SnippetRow]) {
    rows.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.id.cmp(&right.id))
    });
}

fn filtered_rows(rows: &[SnippetRow], query: &str) -> Vec<SnippetRow> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .filter(|row| {
            let haystack = format!(
                "{} {} {} {}",
                row.name,
                row.keyword.as_deref().unwrap_or_default(),
                row.tags.join(" "),
                row.body
            )
            .to_lowercase();
            tokens.iter().all(|token| haystack.contains(token))
        })
        .cloned()
        .collect()
}

fn preview_of(body: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 80;
    let line = body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim();
    let mut preview: String = line.chars().take(MAX_PREVIEW_CHARS).collect();
    if line.chars().count() > MAX_PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str, keyword: Option<&str>, tags: &[&str], body: &str) -> SnippetRow {
        SnippetRow::new(
            id,
            name,
            keyword.map(str::to_owned),
            tags.iter().map(|tag| (*tag).to_owned()).collect(),
            body,
        )
    }

    fn mode() -> SnippetMode {
        SnippetMode::open(vec![
            row(
                "02",
                "Meeting notes",
                Some("meet"),
                &["work"],
                "Agenda\nActions",
            ),
            row("01", "Email signature", None, &["email"], "Best regards"),
        ])
    }

    #[test]
    fn rows_are_sorted_and_previews_are_bounded() {
        let mode = mode();
        assert_eq!(
            mode.rows()
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>(),
            ["Email signature", "Meeting notes"]
        );
        assert_eq!(mode.rows()[0].preview, "Best regards");

        let long = "x".repeat(200);
        let row = SnippetRow::new("01", "Long", None, Vec::new(), long);
        assert_eq!(row.preview.chars().count(), 81);
        assert!(row.preview.ends_with('…'));
    }

    #[test]
    fn query_filters_across_name_keyword_tags_and_body() {
        let mut mode = mode();
        mode.apply_query("meet");
        assert_eq!(mode.rows().len(), 1);
        assert_eq!(mode.rows()[0].name, "Meeting notes");
        assert_eq!(mode.selected(), 0);

        mode.apply_query("email");
        assert_eq!(mode.rows()[0].name, "Email signature");

        mode.apply_query("actions");
        assert_eq!(mode.rows()[0].name, "Meeting notes");

        mode.apply_query("nothing matches");
        assert!(mode.rows().is_empty());
        assert!(mode.selected_row().is_none());

        mode.apply_query("");
        assert_eq!(mode.rows().len(), 2);
        assert_eq!(mode.status(), "2 match(es)");
    }

    #[test]
    fn selection_is_clamped_and_editing_loads_the_row() {
        let mut mode = mode();
        mode.select(99);
        assert_eq!(mode.selected(), 1);
        mode.select(-99);
        assert_eq!(mode.selected(), 0);

        assert!(mode.begin_edit_selected());
        assert_eq!(mode.draft().name, "Email signature");
        assert_eq!(mode.draft().body, "Best regards");
        assert_eq!(mode.draft().keyword, "");
        assert_eq!(mode.draft().tags, "email");
        assert_eq!(mode.draft().tag_list(), ["email"]);

        mode.apply_query("nothing matches");
        assert!(!mode.begin_edit_selected());
        assert_eq!(mode.status(), "Select a snippet first");
    }

    #[test]
    fn create_requires_a_complete_draft() {
        let mut mode = SnippetMode::open(Vec::new());
        assert_eq!(mode.dispatch(SnippetAction::Create), None);
        assert_eq!(mode.status(), "A snippet name and body are required");

        mode.draft_mut().name = "Greeting".to_owned();
        mode.draft_mut().body = "Hello".to_owned();
        mode.draft_mut().tags = " email, ,work ".to_owned();
        let intent = mode.dispatch(SnippetAction::Create).expect("create intent");
        assert_eq!(
            intent,
            SnippetIntent::Create(SnippetDraft {
                name: "Greeting".to_owned(),
                keyword: String::new(),
                body: "Hello".to_owned(),
                tags: " email, ,work ".to_owned(),
            })
        );
        assert_eq!(mode.draft().tag_list(), ["email", "work"]);
    }

    #[test]
    fn selection_actions_require_a_row_and_carry_its_identity() {
        let mut empty = SnippetMode::open(Vec::new());
        for action in [
            SnippetAction::Update,
            SnippetAction::Delete,
            SnippetAction::Copy,
            SnippetAction::Insert,
        ] {
            assert_eq!(empty.dispatch(action), None);
            assert_eq!(empty.status(), "Select a snippet first");
        }

        let mut mode = mode();
        assert_eq!(
            mode.activate(),
            Some(SnippetIntent::Insert {
                id: "01".to_owned()
            })
        );
        assert_eq!(
            mode.dispatch(SnippetAction::Copy),
            Some(SnippetIntent::Copy {
                id: "01".to_owned()
            })
        );
        assert_eq!(
            mode.dispatch(SnippetAction::Delete),
            Some(SnippetIntent::Delete {
                id: "01".to_owned()
            })
        );

        assert!(mode.begin_edit_selected());
        mode.draft_mut().name = "Email signature v2".to_owned();
        assert_eq!(
            mode.dispatch(SnippetAction::Update),
            Some(SnippetIntent::Update {
                id: "01".to_owned(),
                draft: SnippetDraft {
                    name: "Email signature v2".to_owned(),
                    keyword: String::new(),
                    body: "Best regards".to_owned(),
                    tags: "email".to_owned(),
                },
            })
        );
    }

    #[test]
    fn refresh_keeps_the_query_and_clamps_the_selection() {
        let mut mode = mode();
        mode.apply_query("meeting");
        mode.select(0);
        mode.refresh(vec![row("03", "Other", None, &[], "Body")]);
        assert_eq!(mode.query(), "meeting");
        assert!(mode.rows().is_empty());
        assert_eq!(mode.selected(), 0);
        assert_eq!(mode.all_rows().len(), 1);
        assert_eq!(mode.status(), "1 snippet(s) available");
    }
}
