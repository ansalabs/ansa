//! Local feature modes: clipboard history, snippets, scripts and windows.
//!
//! This module is the integration seam between the frozen provider/handler
//! contracts, the feature crates and the GPUI shell. It owns no rendering: the
//! shell asks for bounded row projections and routes activation back here.
//!
//! Every mode is explicit (`clipboard`, `snippets`, `scripts`, `windows`), so
//! the shell does not need a new `CommandKind` for UI navigation. Global search
//! still sees the same features through `ansa_alpha` providers.

use std::time::{SystemTime, UNIX_EPOCH};

use ansa_alpha::{
    ScriptService, SnippetService, clipboard_provider, script_provider, snippet_provider,
    window_provider,
};
use ansa_clipboard::{
    ClipboardContent, ClipboardService, InsertionConfig, InsertionOutcome, InsertionPolicy,
    InsertionTarget, TransactionPaste,
};
use ansa_domain::{Command, CommandId};
use ansa_platform_api::window::perform_window_action;
use ansa_platform_api::window::{WindowAction, WindowInfo, list_windows};
use ansa_scripts::{RunId, ScriptEvent, ScriptId, ScriptLibrary, ScriptRunner};
use ansa_snippets::{PlaceholderContext, SnippetId, SnippetLibrary, expand_placeholders};
use ansa_storage::{SettingKey, SettingValue};
use gpui::{ClipboardItem, Context, Window};

use crate::views::clipboard::{ClipboardAction, ClipboardMode, ClipboardRow, ClipboardStatus};
use crate::views::scripts::{
    ConsoleStream, ScriptAction, ScriptConsoleEvent, ScriptIntent, ScriptRow, ScriptsMode,
};
use crate::views::snippets::{SnippetIntent, SnippetMode, SnippetRow};
use crate::views::windows::{WindowMode, WindowRow};

/// Maximum rows kept in one feature surface.
pub(crate) const MAX_FEATURE_ROWS: usize = 200;

/// One bounded, rendered row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FeatureRowView {
    pub(crate) title: String,
    pub(crate) subtitle: String,
    pub(crate) trailing: String,
    pub(crate) selected: bool,
}

/// Explicit feature prefixes understood by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeatureKind {
    Clipboard,
    Snippets,
    Scripts,
    Windows,
}

impl FeatureKind {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Clipboard => "CLIPBOARD",
            Self::Snippets => "SNIPPETS",
            Self::Scripts => "SCRIPTS",
            Self::Windows => "WINDOWS",
        }
    }

    pub(crate) fn prefix(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::Snippets => "snippets",
            Self::Scripts => "scripts",
            Self::Windows => "windows",
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Clipboard => {
                "Enter inserts (copy-only fallback) · Ctrl+Shift+C copies · pin, delete (selected), clear, pause, resume, private on|off, delete <id>"
            }
            Self::Snippets => {
                "Enter inserts · Ctrl+Shift+C copies · new <name> :: <body> · delete <name>"
            }
            Self::Scripts => {
                "Enter runs or cancels · new <name> :: <program> [args] · delete <name> · cancel"
            }
            Self::Windows => {
                "Enter focuses · append | left, right, top, bottom, center, max, min, restore, next, prev"
            }
        }
    }

    pub(crate) fn primary_label(self) -> &'static str {
        match self {
            Self::Clipboard => "Insert",
            Self::Snippets => "Insert",
            Self::Scripts => "Run",
            Self::Windows => "Focus",
        }
    }
}

/// Splits an explicit feature prefix from the rest of the root query.
pub(crate) fn feature_prefix(query: &str) -> Option<(FeatureKind, &str)> {
    let (head, rest) = query.split_once(' ').unwrap_or((query, ""));
    match head.to_ascii_lowercase().as_str() {
        "clipboard" => Some((FeatureKind::Clipboard, rest)),
        "snippet" | "snippets" => Some((FeatureKind::Snippets, rest)),
        "script" | "scripts" => Some((FeatureKind::Scripts, rest)),
        "window" | "windows" => Some((FeatureKind::Windows, rest)),
        _ => None,
    }
}

/// One active feature surface.
#[derive(Debug)]
pub(crate) enum FeatureMode {
    Clipboard(ClipboardMode),
    Snippets(SnippetMode),
    Scripts(ScriptsMode),
    Windows(WindowMode),
}

impl FeatureMode {
    pub(crate) fn kind(&self) -> FeatureKind {
        match self {
            Self::Clipboard(_) => FeatureKind::Clipboard,
            Self::Snippets(_) => FeatureKind::Snippets,
            Self::Scripts(_) => FeatureKind::Scripts,
            Self::Windows(_) => FeatureKind::Windows,
        }
    }

    pub(crate) fn set_query(&mut self, query: &str) {
        match self {
            Self::Clipboard(mode) => mode.apply_query(query),
            Self::Snippets(mode) => mode.apply_query(query),
            Self::Scripts(mode) => mode.apply_query(query),
            Self::Windows(mode) => mode.apply_query(query),
        }
    }

    pub(crate) fn select(&mut self, delta: i32) {
        match self {
            Self::Clipboard(mode) => mode.select(delta),
            Self::Snippets(mode) => mode.select(delta),
            Self::Scripts(mode) => mode.select(delta),
            Self::Windows(mode) => mode.select(delta),
        }
    }

    pub(crate) fn select_index(&mut self, index: usize) {
        match self {
            Self::Clipboard(mode) => mode.select_index(index),
            Self::Snippets(mode) => mode.select_index(index),
            Self::Scripts(mode) => mode.select_index(index),
            Self::Windows(mode) => mode.select_index(index),
        }
    }

    pub(crate) fn status(&self) -> String {
        match self {
            Self::Clipboard(mode) => match mode.status() {
                ClipboardStatus::Idle => format!("{} item(s)", mode.visible_len()),
                ClipboardStatus::Empty => "No clipboard history matches".to_owned(),
                ClipboardStatus::Locked => "Clipboard history is locked".to_owned(),
                ClipboardStatus::Paused => "Clipboard capture is paused".to_owned(),
                ClipboardStatus::Private => "Private mode: history is not searchable".to_owned(),
                ClipboardStatus::Message(message) => message.clone(),
            },
            Self::Snippets(mode) => mode.status().to_owned(),
            Self::Scripts(mode) => mode.status().to_owned(),
            Self::Windows(mode) => mode.status().to_owned(),
        }
    }

    pub(crate) fn rows(&self) -> Vec<FeatureRowView> {
        match self {
            Self::Clipboard(mode) => {
                let selected = mode.selected_index();
                mode.visible_rows()
                    .enumerate()
                    .map(|(index, row)| clipboard_row_view(row, selected == Some(index)))
                    .collect()
            }
            Self::Snippets(mode) => {
                let selected = mode.selected();
                mode.rows()
                    .iter()
                    .enumerate()
                    .map(|(index, row)| snippet_row_view(row, selected == index))
                    .collect()
            }
            Self::Scripts(mode) => {
                let selected = mode.selected_index();
                mode.visible_rows()
                    .enumerate()
                    .map(|(index, row)| script_row_view(row, selected == Some(index)))
                    .collect()
            }
            Self::Windows(mode) => {
                let selected = mode.selected().map(|row| row.id);
                mode.rows()
                    .iter()
                    .map(|row| window_row_view(row, selected == Some(row.id)))
                    .collect()
            }
        }
    }

    /// Bounded console output for the scripts surface.
    pub(crate) fn console(&self) -> Vec<(bool, String)> {
        let Self::Scripts(mode) = self else {
            return Vec::new();
        };
        mode.console()
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|line| {
                (
                    matches!(line.stream, ConsoleStream::Stderr | ConsoleStream::Error),
                    line.text.clone(),
                )
            })
            .collect()
    }
}

fn bound(value: &str, limit: usize) -> String {
    let mut text: String = value.chars().take(limit).collect();
    if text.chars().count() == limit {
        text.push('…');
    }
    text
}

fn one_line(value: &str, limit: usize) -> String {
    bound(value.lines().next().unwrap_or_default(), limit)
}

fn clipboard_row_view(row: &ClipboardRow, selected: bool) -> FeatureRowView {
    FeatureRowView {
        title: one_line(&row.preview, 96),
        subtitle: format!(
            "{} · {}{}",
            row.source.as_deref().unwrap_or("unknown source"),
            row.summary,
            if row.pinned { " · pinned" } else { "" }
        ),
        trailing: row.format.clone(),
        selected,
    }
}

fn snippet_row_view(row: &SnippetRow, selected: bool) -> FeatureRowView {
    FeatureRowView {
        title: bound(&row.name, 96),
        subtitle: one_line(&row.preview, 110),
        trailing: row
            .keyword
            .as_ref()
            .map(|keyword| format!("{{{keyword}}}"))
            .unwrap_or_default(),
        selected,
    }
}

fn script_row_view(row: &ScriptRow, selected: bool) -> FeatureRowView {
    FeatureRowView {
        title: bound(&row.name, 96),
        subtitle: if row.description.trim().is_empty() {
            one_line(&row.program, 110)
        } else {
            one_line(&row.description, 110)
        },
        trailing: if row.running { "running" } else { "idle" }.to_owned(),
        selected,
    }
}

fn window_row_view(row: &WindowRow, selected: bool) -> FeatureRowView {
    FeatureRowView {
        title: bound(&row.title, 96),
        subtitle: format!(
            "{} · {}{}",
            bound(&row.app, 48),
            row.state,
            if row.focused { " · focused" } else { "" }
        ),
        trailing: row.display.clone(),
        selected,
    }
}

/// Shell-owned local feature state. Services are `!Send` and stay on the UI
/// thread; the render path only reads already-built rows.
#[derive(Debug)]
pub(crate) struct LocalFeatures {
    pub(crate) mode: Option<FeatureMode>,
    pub(crate) snippets: Option<SnippetService>,
    pub(crate) scripts: Option<ScriptService>,
    pub(crate) clipboard: Option<ClipboardService>,
    pub(crate) runner: ScriptRunner,
    pub(crate) windows: Vec<WindowInfo>,
    pub(crate) insertion_target: Option<InsertionTarget>,
    pub(crate) invocation: u64,
    pub(crate) warning: Option<String>,
    pub(crate) script_poll: u64,
    pub(crate) snippets_attempted: bool,
    pub(crate) scripts_attempted: bool,
    pub(crate) clipboard_attempted: bool,
}

impl Default for LocalFeatures {
    fn default() -> Self {
        Self {
            mode: None,
            snippets: None,
            scripts: None,
            clipboard: None,
            runner: ScriptRunner::new(),
            windows: Vec::new(),
            insertion_target: None,
            invocation: 0,
            warning: None,
            script_poll: 0,
            snippets_attempted: false,
            scripts_attempted: false,
            clipboard_attempted: false,
        }
    }
}

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn clipboard_rows(matches: &[ansa_clipboard::ClipboardMatch]) -> Vec<ClipboardRow> {
    matches
        .iter()
        .map(|hit| ClipboardRow {
            id: hit.item.id,
            preview: hit.preview.clone(),
            source: hit
                .item
                .source
                .as_ref()
                .map(|source| source.name().to_owned()),
            format: hit.item.format.label().to_owned(),
            summary: hit.item.summary.label(),
            pinned: hit.item.pinned,
            captured_at: hit.item.captured_at,
        })
        .collect()
}

fn snippet_rows(library: &SnippetLibrary) -> Vec<SnippetRow> {
    library
        .iter()
        .map(|snippet| {
            SnippetRow::new(
                snippet.id().as_str(),
                snippet.name(),
                snippet.keyword().map(str::to_owned),
                snippet.tags().to_vec(),
                snippet.body(),
            )
        })
        .collect()
}

fn script_rows(library: &ScriptLibrary) -> Vec<ScriptRow> {
    library
        .iter()
        .map(|script| {
            let mut row = ScriptRow::new(
                script.id.as_str(),
                script.name.clone(),
                script.program.clone(),
            );
            row.keyword = script.keyword.clone();
            row.description = script.description.clone();
            row
        })
        .collect()
}

impl crate::Launcher {
    /// Loads feature services from the open driver, once.
    pub(crate) fn ensure_local_services(&mut self) {
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        if !self.local.snippets_attempted {
            self.local.snippets_attempted = true;
            match SnippetService::load(driver) {
                Ok(service) => {
                    if let Some(warning) = service.warning() {
                        self.local.warning = Some(warning.to_owned());
                    }
                    self.local.snippets = Some(service);
                }
                Err(error) => self.local.warning = Some(error.to_string()),
            }
        }
        if !self.local.scripts_attempted {
            self.local.scripts_attempted = true;
            match ScriptService::load(driver) {
                Ok(service) => {
                    if let Some(warning) = service.warning() {
                        self.local.warning = Some(warning.to_owned());
                    }
                    self.local.scripts = Some(service);
                }
                Err(error) => self.local.warning = Some(error.to_string()),
            }
        }
        if !self.local.clipboard_attempted {
            self.local.clipboard_attempted = true;
            match driver.open_clipboard(ansa_clipboard::CapturePolicy::default()) {
                Ok(mut service) => {
                    // Pause/private are persisted so a clipboard item copied
                    // while private mode was on cannot be captured merely
                    // because the process restarted.
                    service.set_paused(clipboard_flag(driver, SettingKey::ClipboardPaused));
                    service.set_private_mode(clipboard_flag(driver, SettingKey::ClipboardPrivate));
                    self.local.clipboard = Some(service);
                }
                Err(error) => self.local.warning = Some(error.to_string()),
            }
        }
    }

    /// Rebuilds all feature providers from the current snapshots.
    pub(crate) fn rebuild_feature_providers(&mut self) {
        if let Some(service) = self.local.clipboard.as_mut() {
            if let Ok(matches) = service.search("", 80) {
                self.registry
                    .register_provider(clipboard_provider(&matches));
            }
        } else {
            self.registry.register_provider(clipboard_provider(&[]));
        }
        if let Some(service) = self.local.snippets.as_ref() {
            self.registry
                .register_provider(snippet_provider(service.library()));
        } else {
            self.registry
                .register_provider(snippet_provider(&SnippetLibrary::new()));
        }
        if let Some(service) = self.local.scripts.as_ref() {
            self.registry
                .register_provider(script_provider(service.library()));
        } else {
            self.registry
                .register_provider(script_provider(&ScriptLibrary::new()));
        }
        self.registry
            .register_provider(window_provider(&self.local.windows));
    }

    /// Refreshes the cached window snapshot used by the provider and mode.
    pub(crate) fn refresh_windows(&mut self) {
        self.local.windows = list_windows().unwrap_or_default();
    }

    /// Polls the native clipboard and refreshes the history surface when a new
    /// item is stored. Called from a UI-thread timer, never from render.
    pub(crate) fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        match service.poll(unix_now()) {
            Ok(ansa_clipboard::CaptureReport::Stored(record)) => {
                self.local.warning = None;
                if let Ok(matches) = service.search("", 80) {
                    self.registry
                        .register_provider(clipboard_provider(&matches));
                    if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
                        mode.set_rows(clipboard_rows(&matches));
                    }
                }
                let _ = record;
                cx.notify();
            }
            Ok(_) => {}
            Err(error) => {
                self.local.warning = Some(format!("Clipboard capture: {error}"));
            }
        }
    }

    /// Recomputes the feature mode from the root query.
    pub(crate) fn update_feature_mode(&mut self) {
        let (kind, rest) = match feature_prefix(self.engine.query()) {
            Some(value) => value,
            None => {
                self.local.mode = None;
                return;
            }
        };
        let rest = rest.to_owned();
        let switching = self.local.mode.as_ref().map(FeatureMode::kind) != Some(kind);
        if switching {
            self.ensure_local_services();
            self.rebuild_feature_providers();
            self.local.mode = Some(self.open_feature_mode(kind));
        }
        if let Some(mode) = self.local.mode.as_mut() {
            mode.set_query(&rest);
        }
        if kind == FeatureKind::Clipboard {
            self.refresh_clipboard_rows(&rest);
        }
    }

    fn open_feature_mode(&mut self, kind: FeatureKind) -> FeatureMode {
        match kind {
            FeatureKind::Clipboard => {
                let rows = self
                    .local
                    .clipboard
                    .as_mut()
                    .and_then(|service| service.search("", MAX_FEATURE_ROWS).ok())
                    .map(|matches| clipboard_rows(&matches))
                    .unwrap_or_default();
                let mut mode = ClipboardMode::open(rows);
                if let Some(service) = self.local.clipboard.as_ref() {
                    let state = service.state();
                    mode.set_session(state.locked, state.paused, state.private_mode);
                }
                FeatureMode::Clipboard(mode)
            }
            FeatureKind::Snippets => FeatureMode::Snippets(SnippetMode::open(
                self.local
                    .snippets
                    .as_ref()
                    .map(|service| snippet_rows(service.library()))
                    .unwrap_or_default(),
            )),
            FeatureKind::Scripts => FeatureMode::Scripts(ScriptsMode::new(
                self.local
                    .scripts
                    .as_ref()
                    .map(|service| script_rows(service.library()))
                    .unwrap_or_default(),
            )),
            FeatureKind::Windows => {
                self.refresh_windows();
                FeatureMode::Windows(WindowMode::open())
            }
        }
    }

    fn refresh_clipboard_rows(&mut self, query: &str) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let Ok(matches) = service.search(query, MAX_FEATURE_ROWS) else {
            return;
        };
        let rows = clipboard_rows(&matches);
        let state = service.state();
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_rows(rows);
            mode.set_session(state.locked, state.paused, state.private_mode);
        }
    }

    /// Navigates inside an active feature surface.
    pub(crate) fn feature_navigate(&mut self, delta: i32) {
        if let Some(mode) = self.local.mode.as_mut() {
            mode.select(delta);
        }
    }

    /// Activates the selected feature row or the inline command.
    pub(crate) fn feature_activate(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(kind) = self.local.mode.as_ref().map(FeatureMode::kind) else {
            return false;
        };
        match kind {
            FeatureKind::Clipboard => self.activate_clipboard(window, cx),
            FeatureKind::Snippets => self.activate_snippets(window, cx),
            FeatureKind::Scripts => self.activate_scripts(window, cx),
            FeatureKind::Windows => self.activate_windows(window, cx),
        }
        true
    }

    /// Copy-only action for the selected feature row.
    pub(crate) fn feature_copy(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(kind) = self.local.mode.as_ref().map(FeatureMode::kind) else {
            return false;
        };
        match kind {
            FeatureKind::Clipboard => {
                let action = match self.local.mode.as_mut() {
                    Some(FeatureMode::Clipboard(mode)) => mode.copy_selected(),
                    _ => None,
                };
                if let Some(ClipboardAction::Copy { id }) = action {
                    self.clipboard_action(id, false, cx);
                    return true;
                }
            }
            FeatureKind::Snippets => {
                let intent = match self.local.mode.as_mut() {
                    Some(FeatureMode::Snippets(mode)) => {
                        mode.dispatch(crate::views::snippets::SnippetAction::Copy)
                    }
                    _ => None,
                };
                if let Some(SnippetIntent::Copy { id }) = intent {
                    self.copy_snippet(&id, cx);
                    return true;
                }
            }
            FeatureKind::Scripts => {
                self.status = "Scripts: copy is not a script action".to_owned();
                cx.notify();
                return true;
            }
            FeatureKind::Windows => {
                if let Some(FeatureMode::Windows(mode)) = self.local.mode.as_ref()
                    && let Some(row) = mode.selected()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(row.title.clone()));
                    self.status = format!("Copied window title: {}", row.title);
                    cx.notify();
                }
                return true;
            }
        }
        false
    }

    /// Executes a provider command from the shared search path.
    pub(crate) fn execute_feature_command(
        &mut self,
        namespace: &str,
        command: &Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match namespace {
            "clipboard" => {
                if command.id.as_str() == ansa_alpha::CLIPBOARD_MANAGE_COMMAND_ID {
                    self.reset_root_to_feature(FeatureKind::Clipboard, window, cx);
                    return;
                }
                if let Ok(id) = command.id.local().parse::<u64>() {
                    self.clipboard_action(id, true, cx);
                }
            }
            "snippet" => {
                if command.id.as_str() == ansa_alpha::SNIPPET_MANAGE_COMMAND_ID {
                    self.reset_root_to_feature(FeatureKind::Snippets, window, cx);
                    return;
                }
                self.insert_snippet(command.id.local(), cx);
            }
            "script" => {
                if command.id.as_str() == ansa_alpha::SCRIPT_MANAGE_COMMAND_ID {
                    self.reset_root_to_feature(FeatureKind::Scripts, window, cx);
                    return;
                }
                // Global search should show the same streamed console as the
                // scripts mode, so open the mode before starting the run.
                let id = command.id.local().to_owned();
                self.reset_root_to_feature(FeatureKind::Scripts, window, cx);
                self.run_script(&id, cx);
            }
            "window" => {
                if command.id.as_str() == ansa_alpha::WINDOW_MANAGE_COMMAND_ID {
                    self.reset_root_to_feature(FeatureKind::Windows, window, cx);
                    return;
                }
                if let Ok(id) = command.id.local().parse::<u64>() {
                    self.status = match perform_window_action(id, WindowAction::Focus) {
                        Ok(outcome) => format!("Focus on {}: {outcome}", command.title),
                        Err(error) => format!("Focus on {} failed: {error}", command.title),
                    };
                    cx.notify();
                }
            }
            other => {
                self.status = format!("No local feature handler for namespace {other:?}");
                cx.notify();
            }
        }
    }

    /// Copies the target of a provider command without inserting it.
    pub(crate) fn copy_feature_command(
        &mut self,
        command: &Command,
        cx: &mut Context<Self>,
    ) -> bool {
        match command.id.namespace() {
            "clipboard" => match command.id.local().parse::<u64>() {
                Ok(id) => {
                    self.clipboard_action(id, false, cx);
                    true
                }
                Err(_) => false,
            },
            "snippet" => {
                self.copy_snippet(command.id.local(), cx);
                true
            }
            "window" => {
                cx.write_to_clipboard(ClipboardItem::new_string(command.title.clone()));
                self.status = format!("Copied window title: {}", command.title);
                cx.notify();
                true
            }
            _ => false,
        }
    }

    fn activate_clipboard(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let query = self.feature_query();
        let command = query.trim().to_ascii_lowercase();
        match command.as_str() {
            "clear" => {
                if let Some(service) = self.local.clipboard.as_mut() {
                    match service.clear() {
                        Ok(count) => {
                            self.status = format!("Cleared {count} clipboard item(s)");
                            self.refresh_clipboard_rows("");
                        }
                        Err(error) => self.status = format!("Clear failed: {error}"),
                    }
                }
                self.rebuild_feature_providers();
                cx.notify();
                return;
            }
            "pause" | "resume" => {
                let paused = command == "pause";
                if let Some(service) = self.local.clipboard.as_mut() {
                    service.set_paused(paused);
                    self.status = if paused {
                        "Clipboard capture paused".to_owned()
                    } else {
                        "Clipboard capture resumed".to_owned()
                    };
                }
                self.persist_clipboard_flag(SettingKey::ClipboardPaused, paused);
                self.refresh_clipboard_rows("");
                self.rebuild_feature_providers();
                cx.notify();
                return;
            }
            "private on" | "private off" => {
                let private = command.ends_with("on");
                if let Some(service) = self.local.clipboard.as_mut() {
                    service.set_private_mode(private);
                    self.status = if private {
                        "Private mode on: history search is gated".to_owned()
                    } else {
                        "Private mode off".to_owned()
                    };
                }
                self.persist_clipboard_flag(SettingKey::ClipboardPrivate, private);
                self.refresh_clipboard_rows("");
                self.rebuild_feature_providers();
                cx.notify();
                return;
            }
            _ => {}
        }
        if command == "pin" || command == "unpin" {
            let action = match self.local.mode.as_mut() {
                Some(FeatureMode::Clipboard(mode)) => mode.toggle_pin(),
                _ => None,
            };
            if let Some(ClipboardAction::Pin { id, pinned }) = action {
                let changed = self
                    .local
                    .clipboard
                    .as_mut()
                    .and_then(|service| service.pin(id, pinned).ok())
                    .unwrap_or(false);
                self.status = if changed {
                    format!(
                        "Clipboard item {id} {}",
                        if pinned { "pinned" } else { "unpinned" }
                    )
                } else {
                    format!("Clipboard item {id} was not found")
                };
                self.refresh_clipboard_rows("");
                self.rebuild_feature_providers();
                cx.notify();
                return;
            }
        }
        if command == "delete" {
            let action = match self.local.mode.as_mut() {
                Some(FeatureMode::Clipboard(mode)) => mode.delete_selected(),
                _ => None,
            };
            if let Some(ClipboardAction::Delete { id }) = action {
                self.delete_clipboard_item(id);
                self.refresh_clipboard_rows("");
                self.rebuild_feature_providers();
                cx.notify();
                return;
            }
            self.status = "Select a clipboard item to delete".to_owned();
            cx.notify();
            return;
        }
        if let Some(rest) = command.strip_prefix("delete ")
            && let Ok(id) = rest.trim().parse::<u64>()
        {
            self.delete_clipboard_item(id);
            self.refresh_clipboard_rows("");
            self.rebuild_feature_providers();
            cx.notify();
            return;
        }
        let action = match self.local.mode.as_mut() {
            Some(FeatureMode::Clipboard(mode)) => mode.activate(),
            _ => None,
        };
        if let Some(ClipboardAction::Insert { id }) = action {
            self.clipboard_action(id, true, cx);
        }
    }

    fn delete_clipboard_item(&mut self, id: u64) {
        let deleted = self
            .local
            .clipboard
            .as_mut()
            .and_then(|service| service.delete(id).ok())
            .unwrap_or(false);
        self.status = if deleted {
            format!("Deleted clipboard item {id}")
        } else {
            format!("Clipboard item {id} was not found")
        };
    }

    fn clipboard_action(&mut self, id: u64, insert: bool, cx: &mut Context<Self>) {
        let target = self.local.insertion_target.clone();
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let policy = if insert && target.is_some() {
            InsertionPolicy::Automatic
        } else {
            InsertionPolicy::CopyOnly
        };
        let config = InsertionConfig {
            automatic_enabled: policy == InsertionPolicy::Automatic,
            allow_focus_request: target.is_some(),
            allow_input_injection: target.is_some(),
        };
        let outcome = if let Some(target) = &target {
            let mut host = ansa_platform_api::insertion::system_insertion_host();
            let mut paste = TransactionPaste::new(host.as_mut(), target);
            service.copy_or_insert(id, &mut paste, policy, config)
        } else {
            // No cross-platform target was captured: use the shell clipboard
            // only for the copy half, and never claim insertion.
            match service.store_mut().decrypt_item(id) {
                Ok(decrypted) => {
                    if let ClipboardContent::Text(text) = &decrypted.content {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        self.status = self.status_for_outcome(
                            &InsertionOutcome::Copied { sequence: 0 },
                            "clipboard",
                        );
                    } else {
                        self.status = "File-list insertion is not implemented".to_owned();
                    }
                    Ok(InsertionOutcome::Copied { sequence: 0 })
                }
                Err(error) => Err(error),
            }
        };
        match outcome {
            Ok(outcome) => {
                self.status = self.status_for_outcome(&outcome, "Clipboard item");
            }
            Err(error) => self.status = format!("Clipboard action failed: {error}"),
        }
        if let Ok(command_id) = CommandId::from_parts("clipboard", id.to_string()) {
            self.engine.record_use(&command_id);
        }
        cx.notify();
    }

    fn activate_snippets(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.feature_query();
        let trimmed = query.trim();
        if let Some(payload) = trimmed.strip_prefix("new ") {
            self.create_snippet(payload, window, cx);
            return;
        }
        if let Some(name) = trimmed.strip_prefix("delete ") {
            self.delete_snippet(name.trim(), cx);
            return;
        }
        let intent = match self.local.mode.as_mut() {
            Some(FeatureMode::Snippets(mode)) => mode.activate(),
            _ => None,
        };
        match intent {
            Some(SnippetIntent::Insert { id }) => self.insert_snippet(&id, cx),
            Some(SnippetIntent::Copy { id }) => self.copy_snippet(&id, cx),
            Some(SnippetIntent::Delete { id }) => self.delete_snippet_id(&id, cx),
            Some(SnippetIntent::Create(draft)) => self.create_snippet_from_draft(&draft, cx),
            Some(SnippetIntent::Update { id, draft }) => {
                self.update_snippet(&id, &draft, cx);
            }
            None => {}
        }
    }

    fn activate_scripts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.feature_query();
        let trimmed = query.trim();
        if let Some(payload) = trimmed.strip_prefix("new ") {
            self.create_script(payload, window, cx);
            return;
        }
        if let Some(name) = trimmed.strip_prefix("delete ") {
            self.delete_script(name.trim(), cx);
            return;
        }
        if trimmed.eq_ignore_ascii_case("cancel") {
            if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut()
                && let Some(ScriptIntent::Cancel { run }) = mode.apply_action(ScriptAction::Cancel)
            {
                self.cancel_script(run, cx);
                return;
            }
            self.status = "No script run is active".to_owned();
            cx.notify();
            return;
        }
        let intent = match self.local.mode.as_mut() {
            Some(FeatureMode::Scripts(mode)) => mode.activate(),
            _ => None,
        };
        match intent {
            Some(ScriptIntent::Run { id }) | Some(ScriptIntent::Retry { id }) => {
                self.run_script(&id, cx);
            }
            Some(ScriptIntent::Cancel { run }) => self.cancel_script(run, cx),
            Some(ScriptIntent::Delete { id }) => self.delete_script_id(&id, cx),
            Some(ScriptIntent::Create) => {
                self.status = "Type new <name> :: <program> [args]".to_owned();
                cx.notify();
            }
            Some(ScriptIntent::Edit { .. }) => {
                self.status = "Inline edit is not wired; use new/delete".to_owned();
                cx.notify();
            }
            None => {}
        }
    }

    fn activate_windows(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let query = self.feature_query();
        let (filter, action) = query.split_once('|').unwrap_or((&query, ""));
        let action_text = action.trim();
        let action = if action_text.is_empty() {
            WindowAction::Focus
        } else {
            match WindowAction::parse(action_text) {
                Some(action) => action,
                None => {
                    self.status = format!("Unknown window action: {action_text}");
                    cx.notify();
                    return;
                }
            }
        };
        if let Some(FeatureMode::Windows(mode)) = self.local.mode.as_mut() {
            mode.apply_query(filter.trim());
            let outcome = mode.activate(action);
            self.status = mode.status().to_owned();
            if outcome.is_some() {
                // Ids and geometry are snapshot-scoped; refresh after acting.
                mode.refresh();
                mode.apply_query(filter.trim());
            }
        }
        if self.local.mode.is_some() {
            self.refresh_windows();
            self.rebuild_feature_providers();
        }
        cx.notify();
    }

    fn reset_root_to_feature(
        &mut self,
        kind: FeatureKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        let text = format!("{} ", kind.prefix());
        self.input.update(cx, |input, cx| {
            let length = input.text().encode_utf16().count();
            input.replace_text_in_range(Some(0..length), &text, window, cx);
        });
        cx.notify();
    }

    fn persist_clipboard_flag(&self, key: SettingKey, value: bool) {
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let revision = driver
            .get_setting(key)
            .ok()
            .flatten()
            .and_then(|snapshot| snapshot.revision);
        let _ = driver.set_setting(key, &SettingValue::Bool(value), revision);
    }

    fn status_for_outcome(&self, outcome: &InsertionOutcome, subject: &str) -> String {
        match outcome {
            InsertionOutcome::Copied { .. } => format!("{subject} copied — paste manually"),
            InsertionOutcome::Inserted { .. } => format!("{subject} inserted"),
            InsertionOutcome::CopyFallback { reason, .. } => {
                format!("{subject} copied — {reason}")
            }
            InsertionOutcome::Denied { reason, copied } => format!(
                "{subject} {} — {reason}",
                if *copied { "copied" } else { "denied" }
            ),
            InsertionOutcome::Unverified { reason, .. } => {
                format!("{subject} sent but unverified — {reason}")
            }
        }
    }

    pub(crate) fn feature_query(&self) -> String {
        feature_prefix(self.engine.query())
            .map(|(_, rest)| rest.to_owned())
            .unwrap_or_default()
    }

    fn create_snippet(&mut self, payload: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, body)) = payload.split_once("::") else {
            self.status = "Use: new <name> :: <body>".to_owned();
            cx.notify();
            return;
        };
        let name = name.trim();
        if name.is_empty() || body.trim().is_empty() {
            self.status = "A snippet name and body are required".to_owned();
            cx.notify();
            return;
        }
        let Some(driver) = self.driver.as_ref() else {
            self.status = "Storage is not available".to_owned();
            cx.notify();
            return;
        };
        let Some(service) = self.local.snippets.as_mut() else {
            self.status = "Snippet library is not available".to_owned();
            cx.notify();
            return;
        };
        match service.create(
            driver,
            name,
            None,
            body.trim(),
            [] as [String; 0],
            unix_now(),
        ) {
            Ok(snippet) => {
                self.status = format!("Created snippet {:?}", snippet.name());
                self.refresh_snippet_mode();
                self.rebuild_feature_providers();
                self.reset_root_to_feature(FeatureKind::Snippets, window, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn create_snippet_from_draft(
        &mut self,
        draft: &crate::views::snippets::SnippetDraft,
        cx: &mut Context<Self>,
    ) {
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return;
        };
        let tags = draft.tag_list();
        let keyword = (!draft.keyword.trim().is_empty()).then(|| draft.keyword.trim().to_owned());
        match service.create(
            driver,
            draft.name.trim(),
            keyword,
            draft.body.clone(),
            tags,
            unix_now(),
        ) {
            Ok(snippet) => {
                self.status = format!("Created snippet {:?}", snippet.name());
                self.refresh_snippet_mode();
                self.rebuild_feature_providers();
            }
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn update_snippet(
        &mut self,
        id: &str,
        draft: &crate::views::snippets::SnippetDraft,
        cx: &mut Context<Self>,
    ) {
        let Ok(id) = SnippetId::parse(id) else {
            self.status = "Invalid snippet identity".to_owned();
            cx.notify();
            return;
        };
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return;
        };
        let tags = draft.tag_list();
        let keyword = (!draft.keyword.trim().is_empty()).then(|| draft.keyword.trim().to_owned());
        match service.update(
            driver,
            &id,
            draft.name.trim(),
            keyword,
            draft.body.clone(),
            tags,
            unix_now(),
        ) {
            Ok(snippet) => {
                self.status = format!("Updated snippet {:?}", snippet.name());
                self.refresh_snippet_mode();
                self.rebuild_feature_providers();
            }
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn delete_snippet(&mut self, name: &str, cx: &mut Context<Self>) {
        let id = self.local.snippets.as_ref().and_then(|service| {
            service
                .library()
                .iter()
                .find(|snippet| {
                    snippet.name().eq_ignore_ascii_case(name) || snippet.id().as_str() == name
                })
                .map(|snippet| snippet.id().clone())
        });
        match id {
            Some(id) => self.delete_snippet_id(id.as_str(), cx),
            None => {
                self.status = format!("No snippet named {name:?}");
                cx.notify();
            }
        }
    }

    fn delete_snippet_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let Ok(id) = SnippetId::parse(id) else {
            self.status = "Invalid snippet identity".to_owned();
            cx.notify();
            return;
        };
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return;
        };
        match service.delete(driver, &id) {
            Ok(true) => {
                self.status = "Snippet deleted".to_owned();
                self.refresh_snippet_mode();
                self.rebuild_feature_providers();
            }
            Ok(false) => self.status = "Snippet was not found".to_owned(),
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn refresh_snippet_mode(&mut self) {
        let rows = self
            .local
            .snippets
            .as_ref()
            .map(|service| snippet_rows(service.library()))
            .unwrap_or_default();
        if let Some(FeatureMode::Snippets(mode)) = self.local.mode.as_mut() {
            mode.refresh(rows);
        }
    }

    fn insert_snippet(&mut self, id: &str, cx: &mut Context<Self>) {
        self.paste_snippet(id, true, cx);
    }

    fn copy_snippet(&mut self, id: &str, cx: &mut Context<Self>) {
        self.paste_snippet(id, false, cx);
    }

    fn paste_snippet(&mut self, id: &str, insert: bool, cx: &mut Context<Self>) {
        let Ok(id) = SnippetId::parse(id) else {
            self.status = "Invalid snippet identity".to_owned();
            cx.notify();
            return;
        };
        let Some(snippet) = self
            .local
            .snippets
            .as_ref()
            .and_then(|service| service.library().get(&id).cloned())
        else {
            self.status = "Snippet was not found".to_owned();
            cx.notify();
            return;
        };
        let clipboard_text = cx.read_from_clipboard().and_then(|item| item.text());
        let mut context = PlaceholderContext::new(unix_now());
        if let Some(text) = clipboard_text {
            context = context.with_clipboard_text(text);
        }
        let target = self.local.insertion_target.clone();
        let policy = if insert && target.is_some() {
            InsertionPolicy::Automatic
        } else {
            InsertionPolicy::CopyOnly
        };
        let config = InsertionConfig {
            automatic_enabled: policy == InsertionPolicy::Automatic,
            allow_focus_request: target.is_some(),
            allow_input_injection: target.is_some(),
        };
        let outcome = if let Some(target) = &target {
            let mut host = ansa_platform_api::insertion::system_insertion_host();
            let mut paste = TransactionPaste::new(host.as_mut(), target);
            ansa_snippets::paste_snippet(&mut paste, &snippet, &context, policy, config)
                .map(Some)
                .map_err(|error| error.to_string())
        } else {
            match expand_placeholders(snippet.body(), &context) {
                Ok(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.status = format!("Copied snippet {:?} — paste manually", snippet.name());
                    Ok(Some(InsertionOutcome::Copied { sequence: 0 }))
                }
                Err(error) => Err(error.to_string()),
            }
        };
        match outcome {
            Ok(Some(outcome)) => {
                self.status = self.status_for_outcome(&outcome, "Snippet");
            }
            Ok(None) => {}
            Err(error) => self.status = format!("Snippet action failed: {error}"),
        }
        cx.notify();
    }

    fn create_script(&mut self, payload: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, command)) = payload.split_once("::") else {
            self.status = "Use: new <name> :: <program> [args]".to_owned();
            cx.notify();
            return;
        };
        let name = name.trim();
        let mut parts = command.split_whitespace();
        let Some(program) = parts.next() else {
            self.status = "A program is required".to_owned();
            cx.notify();
            return;
        };
        let args: Vec<String> = parts.map(str::to_owned).collect();
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let Some(service) = self.local.scripts.as_mut() else {
            return;
        };
        match service.create(driver, name, program, args, unix_now()) {
            Ok(script) => {
                self.status = format!("Created script {:?}", script.name);
                self.refresh_script_mode();
                self.rebuild_feature_providers();
                self.reset_root_to_feature(FeatureKind::Scripts, window, cx);
            }
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn delete_script(&mut self, name: &str, cx: &mut Context<Self>) {
        let id = self.local.scripts.as_ref().and_then(|service| {
            service
                .library()
                .iter()
                .find(|script| script.name.eq_ignore_ascii_case(name) || script.id.as_str() == name)
                .map(|script| script.id.clone())
        });
        match id {
            Some(id) => self.delete_script_id(id.as_str(), cx),
            None => {
                self.status = format!("No script named {name:?}");
                cx.notify();
            }
        }
    }

    fn delete_script_id(&mut self, id: &str, cx: &mut Context<Self>) {
        let Ok(id) = ScriptId::new(id) else {
            self.status = "Invalid script identity".to_owned();
            cx.notify();
            return;
        };
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        let Some(service) = self.local.scripts.as_mut() else {
            return;
        };
        match service.delete(driver, &id) {
            Ok(true) => {
                self.status = "Script deleted".to_owned();
                self.refresh_script_mode();
                self.rebuild_feature_providers();
            }
            Ok(false) => self.status = "Script was not found".to_owned(),
            Err(error) => self.status = error.to_string(),
        }
        cx.notify();
    }

    fn refresh_script_mode(&mut self) {
        let rows = self
            .local
            .scripts
            .as_ref()
            .map(|service| script_rows(service.library()))
            .unwrap_or_default();
        if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut() {
            mode.replace_rows(rows);
        }
    }

    fn run_script(&mut self, id: &str, cx: &mut Context<Self>) {
        let Ok(script_id) = ScriptId::new(id) else {
            self.status = "Invalid script identity".to_owned();
            cx.notify();
            return;
        };
        let Some(script) = self
            .local
            .scripts
            .as_ref()
            .and_then(|service| service.library().get(&script_id).cloned())
        else {
            self.status = "Script was not found".to_owned();
            cx.notify();
            return;
        };
        match self.local.runner.start(&script) {
            Ok(run) => {
                if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut() {
                    mode.begin_run(id, run.get());
                }
                self.status = format!("Running {:?}", script.name);
                self.start_script_poll(cx);
            }
            Err(error) => self.status = format!("Could not start script: {error}"),
        }
        cx.notify();
    }

    fn cancel_script(&mut self, run: u64, cx: &mut Context<Self>) {
        let run = RunId::from(run);
        match self.local.runner.cancel(run) {
            Ok(true) => {
                self.status = "Cancelling script run".to_owned();
                self.start_script_poll(cx);
            }
            Ok(false) => self.status = "That script run already finished".to_owned(),
            Err(error) => self.status = format!("Cancel failed: {error}"),
        }
        cx.notify();
    }

    fn start_script_poll(&mut self, cx: &mut Context<Self>) {
        self.local.script_poll = self.local.script_poll.wrapping_add(1);
        let generation = self.local.script_poll;
        cx.spawn(async move |this, cx| {
            // Keep polling while the run is active and for a short grace period
            // afterwards so a terminal event that lands after the last output
            // line is still rendered.
            let mut idle_ticks = 0u8;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(80))
                    .await;
                let (stop, notify) = match this.update(cx, |this, _| {
                    if this.local.script_poll != generation {
                        return (true, false);
                    }
                    let events = this.drain_script_events();
                    let active = this.local.runner.active_runs() > 0;
                    if events || active {
                        idle_ticks = 0;
                    } else {
                        idle_ticks = idle_ticks.saturating_add(1);
                    }
                    (idle_ticks >= 25, events)
                }) {
                    Ok(value) => value,
                    Err(_) => break,
                };
                if notify {
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
                if stop {
                    break;
                }
            }
        })
        .detach();
    }

    /// Drains available runner events into the scripts console. Returns whether
    /// any event was processed.
    pub(crate) fn drain_script_events(&mut self) -> bool {
        let mut processed = false;
        while let Some(event) = self.local.runner.try_recv() {
            processed = true;
            let Some(console) = script_console_event(&event) else {
                continue;
            };
            if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut() {
                mode.handle_event(console);
                self.status = mode.status().to_owned();
            }
        }
        processed
    }
}

fn clipboard_flag(driver: &ansa_alpha::DailyDriver, key: SettingKey) -> bool {
    matches!(
        driver.get_setting(key),
        Ok(Some(snapshot)) if matches!(snapshot.value, SettingValue::Bool(true))
    )
}

fn script_console_event(event: &ScriptEvent) -> Option<ScriptConsoleEvent> {
    match event {
        ScriptEvent::Started => None,
        ScriptEvent::Stdout(line) => Some(ScriptConsoleEvent::Stdout(line.clone())),
        ScriptEvent::Stderr(line) => Some(ScriptConsoleEvent::Stderr(line.clone())),
        ScriptEvent::Exited { code } => Some(ScriptConsoleEvent::Exited { code: *code }),
        ScriptEvent::Killed => Some(ScriptConsoleEvent::Killed),
        ScriptEvent::Error(message) => Some(ScriptConsoleEvent::Error(message.clone())),
        ScriptEvent::Truncated { dropped } => {
            Some(ScriptConsoleEvent::Truncated { dropped: *dropped })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_are_explicit_and_case_insensitive() {
        assert_eq!(
            feature_prefix("clipboard"),
            Some((FeatureKind::Clipboard, ""))
        );
        assert_eq!(
            feature_prefix("Snippets work"),
            Some((FeatureKind::Snippets, "work"))
        );
        assert_eq!(
            feature_prefix("script echo"),
            Some((FeatureKind::Scripts, "echo"))
        );
        assert_eq!(
            feature_prefix("windows | left"),
            Some((FeatureKind::Windows, "| left"))
        );
        assert_eq!(feature_prefix("windowed"), None);
        assert_eq!(feature_prefix("search snippets"), None);
    }

    #[test]
    fn clipboard_projection_keeps_selection_and_bounded_preview() {
        use crate::views::clipboard::ClipboardRow;
        let row = ClipboardRow {
            id: 1,
            preview: "alpha".into(),
            source: Some("Code".into()),
            format: "text".into(),
            summary: "5 characters".into(),
            pinned: true,
            captured_at: 1,
        };
        let mode = FeatureMode::Clipboard(ClipboardMode::open(vec![row]));
        let rows = mode.rows();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].selected);
        assert!(rows[0].subtitle.contains("Code"));
        assert!(rows[0].subtitle.contains("pinned"));
    }

    #[test]
    fn persisted_clipboard_flags_are_read_back() {
        let directory = tempfile::tempdir().expect("tempdir");
        let driver =
            ansa_alpha::DailyDriver::open_storage_only(directory.path()).expect("open driver");
        assert!(!clipboard_flag(&driver, SettingKey::ClipboardPrivate));
        driver
            .set_setting(
                SettingKey::ClipboardPrivate,
                &SettingValue::Bool(true),
                None,
            )
            .expect("persist private");
        driver
            .set_setting(
                SettingKey::ClipboardPaused,
                &SettingValue::Bool(false),
                None,
            )
            .expect("persist pause");
        assert!(clipboard_flag(&driver, SettingKey::ClipboardPrivate));
        assert!(!clipboard_flag(&driver, SettingKey::ClipboardPaused));
    }

    #[test]
    fn script_projection_uses_the_visible_selection() {
        use crate::views::scripts::{ScriptRow, ScriptsMode};
        let mut mode = ScriptsMode::new(vec![
            ScriptRow::new("one", "Echo", "cmd"),
            ScriptRow::new("two", "Ping", "ping"),
        ]);
        mode.apply_query("ping");
        let feature = FeatureMode::Scripts(mode);
        let rows = feature.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "Ping");
    }
}
