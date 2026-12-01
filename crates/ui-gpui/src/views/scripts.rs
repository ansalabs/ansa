#![allow(dead_code)] // A0 integration: the shell/render wiring lands in integration; this file is model-only for now.
//! Scripts view model (GPUI-free).
//!
//! Owns only presentation state for the scripts surface: rows, filtering,
//! selection, a bounded console buffer and one active-run indicator. It does
//! not spawn processes or read storage. A0 maps [`ScriptIntent`] values to the
//! real `ansa_scripts::ScriptRunner` / library and feeds runner events back
//! through [`ScriptConsoleEvent`].

use std::collections::VecDeque;

use super::FeatureView;
use ansa_alpha::SCRIPT_RECORD_KIND;

pub(crate) const VIEW: FeatureView = FeatureView {
    id: "scripts",
    title: "Scripts",
    record_kind: Some(SCRIPT_RECORD_KIND),
    state: "Model only - ansa-scripts has the library and supervised runner; shell wiring is A0 integration",
    owner: "views/scripts.rs",
};

/// Maximum retained console lines.
pub(crate) const MAX_CONSOLE_LINES: usize = 512;
/// Maximum characters retained for one console line.
pub(crate) const MAX_CONSOLE_LINE_CHARS: usize = 1024;
/// Maximum accepted query characters.
pub(crate) const MAX_QUERY_CHARS: usize = 128;

/// One script row rendered by the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptRow {
    /// Local script identity.
    pub(crate) id: String,
    /// Display name.
    pub(crate) name: String,
    /// Optional search keyword.
    pub(crate) keyword: Option<String>,
    /// Program shown as the row subtitle.
    pub(crate) program: String,
    /// Argument vector, shown in the detail pane.
    pub(crate) args: Vec<String>,
    /// Optional working directory.
    pub(crate) cwd: Option<String>,
    /// Free-form description.
    pub(crate) description: String,
    /// Whether this row is the active run.
    pub(crate) running: bool,
}

impl ScriptRow {
    /// Creates an idle row.
    pub(crate) fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        program: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            keyword: None,
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            description: String::new(),
            running: false,
        }
    }

    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let query = query.to_lowercase();
        self.name.to_lowercase().contains(&query)
            || self.id.to_lowercase().contains(&query)
            || self.program.to_lowercase().contains(&query)
            || self.description.to_lowercase().contains(&query)
            || self
                .keyword
                .as_deref()
                .is_some_and(|keyword| keyword.to_lowercase().contains(&query))
    }
}

/// Console stream classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsoleStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
    /// Local status/info text.
    Info,
    /// Local error text or a dropped-output notice.
    Error,
}

/// One bounded console line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConsoleLine {
    /// Stream/source classification.
    pub(crate) stream: ConsoleStream,
    /// Display text (never a secret managed by this crate).
    pub(crate) text: String,
}

/// Actions the model can request from A0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptAction {
    /// Start or focus the selected script.
    Run,
    /// Cancel the active run.
    Cancel,
    /// Run the selected script again after a finished/killed/failed run.
    Retry,
    /// Open the create editor.
    Create,
    /// Open the edit editor for the selected script.
    Edit,
    /// Delete the selected script.
    Delete,
}

impl ScriptAction {
    /// Stable label for menus/status text.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Run => "Run",
            Self::Cancel => "Cancel",
            Self::Retry => "Retry",
            Self::Create => "Create",
            Self::Edit => "Edit",
            Self::Delete => "Delete",
        }
    }
}

/// A concrete request for A0 after a user action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScriptIntent {
    /// Execute the script with this identity.
    Run {
        /// Script identity.
        id: String,
    },
    /// Cancel the active run.
    Cancel {
        /// Run identity returned by `ScriptRunner::start`.
        run: u64,
    },
    /// Execute the selected script again.
    Retry {
        /// Script identity.
        id: String,
    },
    /// Open a blank editor.
    Create,
    /// Open the editor for this script.
    Edit {
        /// Script identity.
        id: String,
    },
    /// Delete this script.
    Delete {
        /// Script identity.
        id: String,
    },
}

/// Event shapes A0 forwards from the supervised runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScriptConsoleEvent {
    /// One stdout line.
    Stdout(String),
    /// One stderr line.
    Stderr(String),
    /// The direct child exited.
    Exited {
        /// Exit code, when known.
        code: Option<i32>,
    },
    /// Cancellation completed.
    Killed,
    /// Runner error/status text.
    Error(String),
    /// Output lines were dropped or truncated.
    Truncated {
        /// Number of lost lines.
        dropped: u64,
    },
}

/// One active-run indicator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RunState {
    /// Script identity currently running, if any.
    pub(crate) script_id: Option<String>,
    /// Runner run identity.
    pub(crate) run_id: Option<u64>,
    /// Whether a run is active.
    pub(crate) running: bool,
    /// Last exit code, if the run exited normally.
    pub(crate) last_exit: Option<i32>,
    /// Whether the last run was cancelled.
    pub(crate) killed: bool,
    /// Total dropped/truncated output lines reported for this run.
    pub(crate) truncated: u64,
    /// Last non-terminal runner error.
    pub(crate) error: Option<String>,
}

/// Bounded, GPUI-free state for the scripts surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScriptsMode {
    rows: Vec<ScriptRow>,
    visible: Vec<usize>,
    selected: Option<usize>,
    query: String,
    console: VecDeque<ConsoleLine>,
    run: RunState,
    status: String,
}

impl Default for ScriptsMode {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl ScriptsMode {
    /// Creates a mode over the supplied rows, selecting the first visible row.
    pub(crate) fn new(rows: Vec<ScriptRow>) -> Self {
        let mut mode = Self {
            rows,
            visible: Vec::new(),
            selected: None,
            query: String::new(),
            console: VecDeque::new(),
            run: RunState::default(),
            status: "Ready".to_owned(),
        };
        mode.refresh_visible(None);
        mode
    }

    /// All rows, in caller-supplied order.
    pub(crate) fn rows(&self) -> &[ScriptRow] {
        &self.rows
    }

    /// Indices into [`Self::rows`] that match the current query.
    pub(crate) fn visible_indices(&self) -> &[usize] {
        &self.visible
    }

    /// Visible rows in display order.
    pub(crate) fn visible_rows(&self) -> impl Iterator<Item = &ScriptRow> + '_ {
        self.visible
            .iter()
            .filter_map(|index| self.rows.get(*index))
    }

    /// Current query text.
    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    /// Selected position within the visible rows.
    pub(crate) fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    /// Selected visible row, if any.
    pub(crate) fn selected_row(&self) -> Option<&ScriptRow> {
        self.selected
            .and_then(|index| self.visible.get(index))
            .and_then(|row| self.rows.get(*row))
    }

    /// Current run state.
    pub(crate) fn run_state(&self) -> &RunState {
        &self.run
    }

    /// Whether a script is currently running.
    pub(crate) fn is_running(&self) -> bool {
        self.run.running
    }

    /// Short status line.
    pub(crate) fn status(&self) -> &str {
        &self.status
    }

    /// Replace the shell-supplied status line.
    pub(crate) fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
    }

    /// Bounded console lines, oldest first.
    pub(crate) fn console(&self) -> &VecDeque<ConsoleLine> {
        &self.console
    }

    /// Replaces the query and recomputes the visible rows, preserving the
    /// selected identity when it still matches.
    pub(crate) fn apply_query(&mut self, query: &str) {
        let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
        self.query = query;
        self.refresh_visible(None);
    }

    /// Moves the selection by `delta` within the visible rows, clamped.
    pub(crate) fn select(&mut self, delta: i32) {
        if self.visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self.selected.unwrap_or(0) as isize;
        let max = self.visible.len() as isize - 1;
        let next = (current + delta as isize).clamp(0, max);
        self.selected = Some(next as usize);
    }

    /// Selects a visible position for mouse/keyboard hit-testing.
    pub(crate) fn select_index(&mut self, index: usize) {
        if index < self.visible.len() {
            self.selected = Some(index);
        }
    }

    /// Replaces all rows (for example after a library refresh).
    pub(crate) fn replace_rows(&mut self, mut rows: Vec<ScriptRow>) {
        let selected_id = self.selected_row().map(|row| row.id.clone());
        for row in &mut rows {
            row.running = self.run.running && self.run.script_id.as_deref() == Some(&row.id);
        }
        self.rows = rows;
        self.refresh_visible(selected_id.as_deref());
    }

    /// Inserts or replaces a row by identity.
    pub(crate) fn upsert_row(&mut self, row: ScriptRow) {
        let selected_id = self.selected_row().map(|current| current.id.clone());
        if let Some(existing) = self.rows.iter_mut().find(|current| current.id == row.id) {
            *existing = row;
        } else {
            self.rows.push(row);
        }
        self.refresh_visible(selected_id.as_deref());
    }

    /// Removes a row by identity. Returns whether a row was removed.
    pub(crate) fn remove_row(&mut self, id: &str) -> bool {
        let Some(position) = self.rows.iter().position(|row| row.id == id) else {
            return false;
        };
        self.rows.remove(position);
        self.refresh_visible(None);
        true
    }

    /// Marks a script as the active run and appends an informational line.
    pub(crate) fn begin_run(&mut self, script_id: impl Into<String>, run_id: u64) {
        let script_id = script_id.into();
        self.console.clear();
        for row in &mut self.rows {
            row.running = row.id == script_id;
        }
        self.run = RunState {
            script_id: Some(script_id.clone()),
            run_id: Some(run_id),
            running: true,
            ..RunState::default()
        };
        self.status = format!("Running {}", self.display_name(&script_id));
        self.push_console(ConsoleStream::Info, format!("Started run {run_id}"));
    }

    /// Applies one runner event to the console and run indicator.
    pub(crate) fn handle_event(&mut self, event: ScriptConsoleEvent) {
        match event {
            ScriptConsoleEvent::Stdout(text) => {
                self.push_console(ConsoleStream::Stdout, text);
            }
            ScriptConsoleEvent::Stderr(text) => {
                self.push_console(ConsoleStream::Stderr, text);
            }
            ScriptConsoleEvent::Exited { code } => {
                self.finish_run();
                self.run.last_exit = code;
                self.status = match code {
                    Some(code) => format!("Exited with code {code}"),
                    None => "Exited".to_owned(),
                };
                self.push_console(ConsoleStream::Info, self.status.clone());
            }
            ScriptConsoleEvent::Killed => {
                self.finish_run();
                self.run.killed = true;
                self.status = "Cancelled".to_owned();
                self.push_console(ConsoleStream::Info, "Run cancelled".to_owned());
            }
            ScriptConsoleEvent::Error(message) => {
                let message = bounded_text(&message, MAX_CONSOLE_LINE_CHARS);
                self.run.error = Some(message.clone());
                self.status = "Runner error".to_owned();
                self.push_console(ConsoleStream::Error, message);
            }
            ScriptConsoleEvent::Truncated { dropped } => {
                self.run.truncated = self.run.truncated.saturating_add(dropped);
                self.push_console(
                    ConsoleStream::Error,
                    format!("{dropped} output line(s) dropped or truncated"),
                );
            }
        }
    }

    /// Appends one bounded console line, evicting the oldest at the cap.
    pub(crate) fn push_console(&mut self, stream: ConsoleStream, text: impl Into<String>) {
        let text = bounded_text(&text.into(), MAX_CONSOLE_LINE_CHARS);
        if self.console.len() >= MAX_CONSOLE_LINES {
            self.console.pop_front();
        }
        self.console.push_back(ConsoleLine { stream, text });
    }

    /// Clears the console buffer without touching the active run.
    pub(crate) fn clear_console(&mut self) {
        self.console.clear();
    }

    /// Actions currently meaningful for the shell.
    pub(crate) fn available_actions(&self) -> Vec<ScriptAction> {
        if self.run.running {
            return vec![ScriptAction::Cancel];
        }
        if self.selected_row().is_none() {
            return vec![ScriptAction::Create];
        }
        let mut actions = vec![
            ScriptAction::Run,
            ScriptAction::Create,
            ScriptAction::Edit,
            ScriptAction::Delete,
        ];
        if self.run.last_exit.is_some() || self.run.killed || self.run.error.is_some() {
            actions.push(ScriptAction::Retry);
        }
        actions
    }

    /// Maps an explicit action to an A0 intent.
    pub(crate) fn apply_action(&mut self, action: ScriptAction) -> Option<ScriptIntent> {
        match action {
            ScriptAction::Cancel => self
                .run
                .run_id
                .filter(|_| self.run.running)
                .map(|run| ScriptIntent::Cancel { run }),
            ScriptAction::Create => Some(ScriptIntent::Create),
            ScriptAction::Run | ScriptAction::Retry | ScriptAction::Edit | ScriptAction::Delete => {
                if self.run.running {
                    return self.run.run_id.map(|run| ScriptIntent::Cancel { run });
                }
                let id = self.selected_row()?.id.clone();
                Some(match action {
                    ScriptAction::Run => ScriptIntent::Run { id },
                    ScriptAction::Retry => ScriptIntent::Retry { id },
                    ScriptAction::Edit => ScriptIntent::Edit { id },
                    ScriptAction::Delete => ScriptIntent::Delete { id },
                    ScriptAction::Cancel | ScriptAction::Create => unreachable!(),
                })
            }
        }
    }

    /// Default activation only controls the selected script.
    pub(crate) fn activate(&mut self) -> Option<ScriptIntent> {
        if self.run.running {
            if self.selected_row().is_some_and(|row| row.running) {
                self.apply_action(ScriptAction::Cancel)
            } else {
                None
            }
        } else {
            self.apply_action(ScriptAction::Run)
        }
    }

    fn finish_run(&mut self) {
        self.run.running = false;
        for row in &mut self.rows {
            row.running = false;
        }
    }

    fn display_name(&self, id: &str) -> String {
        self.rows
            .iter()
            .find(|row| row.id == id)
            .map_or_else(|| id.to_owned(), |row| row.name.clone())
    }

    fn refresh_visible(&mut self, preserve_id: Option<&str>) {
        let previous_id = preserve_id
            .map(str::to_owned)
            .or_else(|| self.selected_row().map(|row| row.id.clone()));
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.matches(&self.query).then_some(index))
            .collect();
        self.selected = previous_id
            .and_then(|id| {
                self.visible
                    .iter()
                    .position(|index| self.rows.get(*index).is_some_and(|row| row.id == id))
            })
            .or_else(|| (!self.visible.is_empty()).then_some(0));
    }
}

fn bounded_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut bounded: String = text.chars().take(max_chars - 3).collect();
    bounded.push_str("...");
    bounded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode() -> ScriptsMode {
        let mut build = ScriptRow::new("build", "Build", "cargo");
        build.keyword = Some("bp".to_owned());
        ScriptsMode::new(vec![
            build,
            ScriptRow::new("deploy", "Deploy", "deploy.ps1"),
            ScriptRow::new("server", "Build server", "start.ps1"),
        ])
    }

    #[test]
    fn query_filters_rows_and_keeps_selection_in_range() {
        let mut mode = mode();
        assert_eq!(mode.visible_indices().len(), 3);
        assert_eq!(mode.selected_index(), Some(0));

        mode.apply_query("build");
        assert_eq!(mode.visible_indices().len(), 2);
        assert_eq!(mode.selected_row().unwrap().id, "build");

        mode.select(1);
        assert_eq!(mode.selected_row().unwrap().id, "server");
        mode.select(99);
        assert_eq!(mode.selected_index(), Some(1));
        mode.apply_query("bp");
        assert_eq!(mode.visible_indices().len(), 1);
        assert_eq!(mode.selected_row().unwrap().id, "build");

        mode.apply_query("none");
        assert_eq!(mode.selected_index(), None);
        assert!(mode.visible_rows().next().is_none());
    }

    #[test]
    fn console_is_bounded_by_line_count_and_line_length() {
        let mut mode = mode();
        for index in 0..(MAX_CONSOLE_LINES + 20) {
            mode.push_console(ConsoleStream::Stdout, format!("line {index}"));
        }
        assert_eq!(mode.console().len(), MAX_CONSOLE_LINES);
        assert_eq!(mode.console().front().unwrap().text, "line 20");
        assert_eq!(
            mode.console().back().unwrap().text,
            format!("line {}", MAX_CONSOLE_LINES + 19)
        );

        mode.clear_console();
        mode.push_console(
            ConsoleStream::Stderr,
            "x".repeat(MAX_CONSOLE_LINE_CHARS * 2),
        );
        assert_eq!(mode.console().len(), 1);
        let text = &mode.console()[0].text;
        assert_eq!(text.chars().count(), MAX_CONSOLE_LINE_CHARS);
        assert!(text.ends_with("..."));
    }

    #[test]
    fn run_lifecycle_and_actions_are_truthful() {
        let mut mode = mode();
        assert_eq!(
            mode.activate(),
            Some(ScriptIntent::Run {
                id: "build".to_owned()
            })
        );
        assert_eq!(
            mode.available_actions(),
            vec![
                ScriptAction::Run,
                ScriptAction::Create,
                ScriptAction::Edit,
                ScriptAction::Delete
            ]
        );

        mode.begin_run("build", 7);
        assert!(mode.is_running());
        assert!(mode.rows()[0].running);
        assert_eq!(mode.activate(), Some(ScriptIntent::Cancel { run: 7 }));
        assert_eq!(mode.available_actions(), vec![ScriptAction::Cancel]);
        mode.apply_query("deploy");
        assert_eq!(
            mode.activate(),
            None,
            "Enter on a different script must not cancel the build"
        );
        mode.replace_rows(vec![
            ScriptRow::new("build", "Build all", "cargo"),
            ScriptRow::new("deploy", "Deploy", "deploy.ps1"),
        ]);
        mode.apply_query("build");
        assert_eq!(mode.activate(), Some(ScriptIntent::Cancel { run: 7 }));

        mode.handle_event(ScriptConsoleEvent::Stdout("hello".to_owned()));
        mode.handle_event(ScriptConsoleEvent::Truncated { dropped: 3 });
        mode.handle_event(ScriptConsoleEvent::Exited { code: Some(0) });

        assert!(!mode.is_running());
        assert_eq!(mode.run_state().last_exit, Some(0));
        assert_eq!(mode.run_state().truncated, 3);
        assert_eq!(mode.status(), "Exited with code 0");
        assert!(mode.available_actions().contains(&ScriptAction::Retry));
        assert!(!mode.rows()[0].running);

        mode.begin_run("deploy", 8);
        assert_eq!(mode.run_state().script_id.as_deref(), Some("deploy"));
        assert_eq!(
            mode.console().len(),
            1,
            "new output must not contain the previous run"
        );
    }

    #[test]
    fn delete_and_upsert_keep_the_model_consistent() {
        let mut mode = mode();
        assert!(mode.remove_row("deploy"));
        assert!(!mode.remove_row("deploy"));
        assert_eq!(mode.rows().len(), 2);
        assert_eq!(mode.visible_rows().count(), 2);

        let mut edited = ScriptRow::new("build", "Build all", "cargo");
        edited.description = "workspace".to_owned();
        mode.upsert_row(edited);
        assert_eq!(mode.rows().len(), 2);
        assert_eq!(mode.rows()[0].name, "Build all");
    }
}
