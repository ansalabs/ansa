//! Local feature modes: clipboard history, snippets, scripts and windows.
//!
//! This module is the integration seam between the frozen provider/handler
//! contracts, the feature crates and the GPUI shell. It owns no rendering: the
//! shell asks for bounded row projections and routes activation back here.
//!
//! Every mode is explicit (`clipboard`, `snippets`, `scripts`, `windows`), so
//! the shell does not need a new `CommandKind` for UI navigation. Global search
//! still sees the same features through `ansa_alpha` providers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
use gpui::{ClipboardItem, Context, Focusable, RenderImage, Window};

use crate::compat;
use crate::views::clipboard::{
    ClipboardAction, ClipboardKind, ClipboardMode, ClipboardPreview, ClipboardRow, ClipboardStatus,
    ClipboardTypeFilter, ImagePreview, LinkPreview, LinkPreviewStatus,
};
use crate::views::scripts::{
    ConsoleStream, ScriptAction, ScriptConsoleEvent, ScriptIntent, ScriptRow, ScriptsMode,
};
use crate::views::snippets::{SnippetIntent, SnippetMode, SnippetRow};
use crate::views::windows::{WindowMode, WindowRow};

/// Maximum rows kept in one feature surface.
pub(crate) const MAX_FEATURE_ROWS: usize = 200;
/// Maximum characters decrypted for one preview pane.
pub(crate) const MAX_CLIPBOARD_PREVIEW_CHARS: usize = 64 * 1024;

/// One keyboard action in the clipboard action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardMenuAction {
    CopyAndClose,
    Copy,
    Pin,
    Delete,
    Clear,
    Pause,
    Private,
    CycleType,
    Refresh,
}

/// One action in the snippet action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SnippetMenuAction {
    Insert,
    Copy,
    Edit,
    Duplicate,
    New,
    NewFromClipboard,
    Delete,
}

/// One action in the script action menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScriptMenuAction {
    Run,
    Edit,
    Duplicate,
    New,
    ClearConsole,
    Delete,
}

/// Which editor a [`FeatureForm`] drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FormKind {
    Snippet { id: Option<String>, duplicate: bool },
    Script { id: Option<String>, duplicate: bool },
}

/// Editable form state. Values map to the field order shown by the surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FeatureForm {
    pub(crate) kind: FormKind,
    pub(crate) values: Vec<String>,
    pub(crate) focus: usize,
    pub(crate) error: Option<String>,
}

impl FeatureForm {
    pub(crate) fn is_snippet(&self) -> bool {
        matches!(self.kind, FormKind::Snippet { .. })
    }

    pub(crate) fn is_script(&self) -> bool {
        matches!(self.kind, FormKind::Script { .. })
    }

    pub(crate) fn title(&self) -> &'static str {
        match &self.kind {
            FormKind::Snippet { id: None, .. } => "New Snippet",
            FormKind::Snippet { id: Some(_), .. } => "Edit Snippet",
            FormKind::Script { id: None, .. } => "New Script",
            FormKind::Script { id: Some(_), .. } => "Edit Script",
        }
    }

    pub(crate) fn field_labels(&self) -> &'static [&'static str] {
        if self.is_snippet() {
            &["Name", "Keyword", "Tags", "Body"]
        } else {
            &[
                "Name",
                "Keyword",
                "Program",
                "Arguments",
                "Working directory",
                "Description",
            ]
        }
    }

    pub(crate) fn placeholders(&self) -> &'static [&'static str] {
        if self.is_snippet() {
            &[
                "Snippet name",
                "optional trigger, e.g. sig",
                "comma-separated tags",
                "Text to insert. Use \\n for a line break.",
            ]
        } else {
            &[
                "Script name",
                "optional trigger, e.g. bp",
                "Executable or script path",
                "Arguments, space-separated; quote values with spaces",
                "optional working directory",
                "What this script does",
            ]
        }
    }

    pub(crate) fn field_count(&self) -> usize {
        self.field_labels().len()
    }
}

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
        title: one_line(&row.label, 120),
        subtitle: format!(
            "{} · {}{}",
            row.source
                .as_ref()
                .map_or("unknown source", ansa_clipboard::SourceApp::name),
            row.summary,
            if row.pinned { " · pinned" } else { "" }
        ),
        trailing: row.kind.label().to_owned(),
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
    pub(crate) clipboard_menu: Option<usize>,
    pub(crate) clipboard_type_open: bool,
    pub(crate) snippet_menu: Option<usize>,
    pub(crate) script_menu: Option<usize>,
    pub(crate) form: Option<FeatureForm>,
    pub(crate) link_cache: HashMap<String, LinkPreview>,
    image_previews: VecDeque<(u64, Option<Arc<RenderImage>>)>,
    image_preview_running: bool,
    image_preview_generation: u64,
    pub(crate) link_loading: HashSet<String>,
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
            clipboard_menu: None,
            clipboard_type_open: false,
            snippet_menu: None,
            script_menu: None,
            form: None,
            link_cache: HashMap::new(),
            image_previews: VecDeque::new(),
            image_preview_running: false,
            image_preview_generation: 0,
            link_loading: HashSet::new(),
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
        .map(|hit| {
            let kind = if hit.item.format == ansa_clipboard::ClipboardFormat::Image {
                crate::views::clipboard::ClipboardKind::Image
            } else {
                crate::views::clipboard::ClipboardKind::from_text(&hit.preview)
            };
            let label = match kind {
                crate::views::clipboard::ClipboardKind::Image => hit.item.summary.label(),
                _ => one_line(&hit.preview, 120),
            };
            let (characters, dimensions) = match hit.item.summary {
                ansa_clipboard::ItemSummary::Text { characters } => (Some(characters), None),
                ansa_clipboard::ItemSummary::Image { width, height } => {
                    (None, (width > 0 && height > 0).then_some((width, height)))
                }
                _ => (None, None),
            };
            let complete_first_line = hit.preview.contains('\n')
                || characters.is_none_or(|count| count <= ansa_clipboard::SEARCH_PREVIEW_CHARS);
            let url = (kind == ClipboardKind::Link && complete_first_line).then(|| {
                hit.preview
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            });
            ClipboardRow {
                id: hit.item.id,
                preview: hit.preview.clone(),
                label,
                kind,
                source: hit.item.source.clone(),
                format: hit.item.format.label().to_owned(),
                summary: hit.item.summary.label(),
                characters,
                dimensions,
                url,
                pinned: hit.item.pinned,
                captured_at: hit.item.captured_at,
                first_copied_at: hit.item.first_copied_at.unwrap_or(hit.item.captured_at),
                last_copied_at: hit.item.last_copied_at.unwrap_or(hit.item.captured_at),
                copy_count: hit.item.copy_count,
            }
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
            row.args = script.args.clone();
            row.cwd = script
                .cwd
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned());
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

    /// Records that Snipping Tool's capture overlay is foreground.
    ///
    /// Windows can clear clipboard ownership before the image is observed, so
    /// this bounded hint lets the next ownerless image keep the Snipping Tool
    /// identity. It is not proof and expires quickly.
    #[cfg(windows)]
    pub(crate) fn note_screenshot_tool_foreground(&mut self) {
        if ansa_clipboard::foreground_is_snipping_tool()
            && let Some(service) = self.local.clipboard.as_mut()
        {
            service
                .store_mut()
                .expect_source(ansa_clipboard::snipping_tool_source(), unix_now() + 15);
        }
    }

    /// Polls the native clipboard and refreshes the history surface when a new
    /// item is stored. Called from a UI-thread timer, never from render.
    pub(crate) fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let mut stored = false;
        let mut stored_text = None;
        match service.poll(unix_now()) {
            Ok(ansa_clipboard::CaptureReport::Stored(record)) => {
                self.local.warning = None;
                if let Ok(matches) = service.search("", 80) {
                    self.registry
                        .register_provider(clipboard_provider(&matches));
                    if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
                        mode.set_now(unix_now());
                        mode.set_rows(clipboard_rows(&matches));
                    }
                }
                stored = true;
                if record.item.format == ansa_clipboard::ClipboardFormat::Text {
                    stored_text = Some(record.item.id);
                }
            }
            Ok(_) => {}
            Err(error) => {
                self.local.warning = Some(format!("Clipboard capture: {error}"));
            }
        }
        let prefetch = stored_text.and_then(|id| {
            self.local.clipboard.as_mut().and_then(|service| {
                let decrypted = service.store_mut().decrypt_item(id).ok()?;
                let ClipboardContent::Text(text) = &decrypted.content else {
                    return None;
                };
                let first = text.lines().next()?.trim();
                let lower = first.to_ascii_lowercase();
                (lower.starts_with("http://") || lower.starts_with("https://"))
                    .then(|| first.to_owned())
            })
        });
        if let Some(url) = prefetch {
            // Prefetch the newest copied link so opening the history later is
            // instant. Only one bounded fetch is started per new link.
            self.start_link_preview_fetch(url, cx);
        }
        if stored {
            self.load_clipboard_preview(cx);
            cx.notify();
        }
        self.warm_image_previews(cx);
    }

    /// Recomputes the feature mode from the root query.
    pub(crate) fn update_feature_mode(&mut self, cx: &mut Context<Self>) {
        let (kind, rest) = match feature_prefix(self.engine.query()) {
            Some(value) => value,
            None => {
                if self.local.mode.take().is_some() {
                    self.set_input_placeholder("Search apps and commands…", cx);
                }
                return;
            }
        };
        let rest = rest.to_owned();
        let switching = self.local.mode.as_ref().map(FeatureMode::kind) != Some(kind);
        if switching {
            self.local.clipboard_menu = None;
            self.local.clipboard_type_open = false;
            self.local.snippet_menu = None;
            self.local.script_menu = None;
            self.local.form = None;
            self.ensure_local_services();
            self.rebuild_feature_providers();
            self.local.mode = Some(self.open_feature_mode(kind));
            self.set_input_placeholder(feature_placeholder(kind), cx);
        }
        if let Some(mode) = self.local.mode.as_mut() {
            mode.set_query(&rest);
        }
        if kind == FeatureKind::Clipboard {
            self.refresh_clipboard_rows(&rest, cx);
            self.warm_image_previews(cx);
            if switching {
                self.prefetch_visible_links(cx);
            }
        }
    }

    fn set_input_placeholder(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_placeholder(text, cx));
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
                mode.set_now(unix_now());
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

    fn refresh_clipboard_rows(&mut self, query: &str, cx: &mut Context<Self>) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let Ok(matches) = service.search(query, MAX_FEATURE_ROWS) else {
            return;
        };
        let rows = clipboard_rows(&matches);
        let state = service.state();
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_now(unix_now());
            mode.set_rows(rows);
            mode.set_session(state.locked, state.paused, state.private_mode);
        }
        self.load_clipboard_preview(cx);
    }

    /// Navigates inside an active feature surface.
    pub(crate) fn feature_navigate(&mut self, delta: i32, cx: &mut Context<Self>) {
        if let Some(mode) = self.local.mode.as_mut() {
            mode.select(delta);
        }
        if matches!(
            self.local.mode.as_ref().map(FeatureMode::kind),
            Some(FeatureKind::Clipboard)
        ) {
            self.load_clipboard_preview(cx);
        }
    }

    /// Selects a row from a pointer click.
    pub(crate) fn select_feature_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(mode) = self.local.mode.as_mut() {
            mode.select_index(index);
        }
        if matches!(
            self.local.mode.as_ref().map(FeatureMode::kind),
            Some(FeatureKind::Clipboard)
        ) {
            self.load_clipboard_preview(cx);
        }
    }

    /// Current clipboard type filter, if the clipboard mode is active.
    pub(crate) fn clipboard_type_filter(&self) -> Option<ClipboardTypeFilter> {
        match self.local.mode.as_ref() {
            Some(FeatureMode::Clipboard(mode)) => Some(mode.type_filter()),
            _ => None,
        }
    }

    /// Sets the clipboard type filter and refreshes the selected preview.
    pub(crate) fn set_clipboard_type_filter(
        &mut self,
        filter: ClipboardTypeFilter,
        cx: &mut Context<Self>,
    ) {
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_type_filter(filter);
        }
        self.local.clipboard_type_open = false;
        self.load_clipboard_preview(cx);
    }

    /// Cycles All → Text → Link → Image for a keyboard fallback.
    pub(crate) fn cycle_clipboard_type_filter(&mut self, cx: &mut Context<Self>) {
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.cycle_type_filter();
        }
        self.load_clipboard_preview(cx);
    }

    /// Whether the type dropdown is open.
    pub(crate) fn clipboard_type_open(&self) -> bool {
        self.local.clipboard_type_open
    }

    /// Toggles the type dropdown.
    pub(crate) fn toggle_clipboard_type_menu(&mut self) {
        self.local.clipboard_type_open = !self.local.clipboard_type_open;
        self.local.clipboard_menu = None;
    }

    /// Loads the full selected-item preview from the sealed store.
    pub(crate) fn load_clipboard_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(service) = self.local.clipboard.as_ref() {
            let state = service.state();
            if state.locked || state.private_mode {
                self.clear_image_previews(cx);
                if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
                    mode.set_preview(None);
                }
                return;
            }
            self.local.image_previews.retain(|(id, image)| {
                let keep = service.items().iter().any(|item| item.id == *id);
                if !keep && let Some(image) = image {
                    cx.drop_image(Arc::clone(image), None);
                }
                keep
            });
        }
        let row = match self.local.mode.as_ref() {
            Some(FeatureMode::Clipboard(mode)) => mode.selected().cloned(),
            _ => None,
        };
        let Some(row) = row else {
            if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
                mode.set_preview(None);
            }
            return;
        };
        if row.kind == ClipboardKind::Image {
            self.load_image_preview(row, cx);
            return;
        }
        let decrypted = match self.local.clipboard.as_mut() {
            Some(service) => service.store_mut().decrypt_item(row.id),
            None => return,
        };
        let mut text;
        let mut url = row.url.clone();
        let mut characters = row.characters;
        match decrypted {
            Ok(decrypted) => match &decrypted.content {
                ClipboardContent::Text(value) => {
                    text = value.clone();
                    if row.kind == ClipboardKind::Link {
                        url = text.lines().next().map(|line| line.trim().to_owned());
                    }
                    characters = characters.or_else(|| Some(text.chars().count()));
                }
                ClipboardContent::FileList(paths) => {
                    text = paths.join("\n");
                    characters = characters.or_else(|| Some(text.chars().count()));
                }
                ClipboardContent::Image { .. } => return,
            },
            Err(error) => {
                if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
                    mode.set_preview(None);
                    mode.set_status(ClipboardStatus::Message(format!(
                        "Preview unavailable: {error}"
                    )));
                }
                return;
            }
        }
        let total_chars = characters.unwrap_or_else(|| text.chars().count());
        let truncated = text.chars().count() > MAX_CLIPBOARD_PREVIEW_CHARS;
        if truncated {
            text = text.chars().take(MAX_CLIPBOARD_PREVIEW_CHARS).collect();
        }
        let words = text.split_whitespace().count();
        let link_url = (row.kind == ClipboardKind::Link)
            .then(|| url.clone().unwrap_or_default())
            .filter(|value| !value.is_empty());
        let cached = link_url
            .as_ref()
            .and_then(|value| self.local.link_cache.get(value).cloned());
        let link =
            (row.kind == ClipboardKind::Link).then(|| cached.unwrap_or_else(LinkPreview::loading));
        let preview = ClipboardPreview {
            kind: row.kind,
            text,
            characters: total_chars,
            words,
            dimensions: row.dimensions,
            url,
            truncated,
            source: row.source.clone(),
            first_copied_at: row.first_copied_at,
            last_copied_at: row.last_copied_at,
            copy_count: row.copy_count,
            pinned: row.pinned,
            link,
            image: ImagePreview::Unavailable,
        };
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_preview(Some(preview));
        }
        if let Some(url) = link_url {
            self.start_link_preview_fetch(url, cx);
        }
    }

    fn clear_image_previews(&mut self, cx: &mut Context<Self>) {
        self.local.image_preview_generation = self.local.image_preview_generation.wrapping_add(1);
        for (_, image) in self.local.image_previews.drain(..) {
            if let Some(image) = image {
                cx.drop_image(image, None);
            }
        }
    }

    fn load_image_preview(&mut self, row: ClipboardRow, cx: &mut Context<Self>) {
        let id = row.id;
        let cached = self
            .local
            .image_previews
            .iter()
            .position(|(key, _)| *key == id);
        let image = if let Some(cached) = cached {
            let entry = self
                .local
                .image_previews
                .remove(cached)
                .expect("cached position");
            let preview = entry
                .1
                .clone()
                .map_or(ImagePreview::Unavailable, ImagePreview::Ready);
            self.local.image_previews.push_back(entry);
            preview
        } else {
            ImagePreview::Pending
        };
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_preview(Some(ClipboardPreview {
                kind: row.kind,
                text: row.preview,
                characters: 0,
                words: 0,
                dimensions: row.dimensions,
                url: None,
                truncated: false,
                source: row.source,
                first_copied_at: row.first_copied_at,
                last_copied_at: row.last_copied_at,
                copy_count: row.copy_count,
                pinned: row.pinned,
                link: None,
                image,
            }));
        }
        self.warm_image_previews(cx);
    }

    fn warm_image_previews(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let state = service.state();
        if state.locked || state.private_mode {
            self.clear_image_previews(cx);
            return;
        }
        if self.local.image_preview_running {
            return;
        }
        let selected = match self.local.mode.as_ref() {
            Some(FeatureMode::Clipboard(mode)) => mode
                .selected()
                .filter(|row| row.kind == ClipboardKind::Image)
                .map(|row| row.id),
            _ => None,
        };
        let recent = service
            .items()
            .iter()
            .filter(|item| item.format == ansa_clipboard::ClipboardFormat::Image)
            .take(3)
            .map(|item| item.id);
        let Some(id) = selected.into_iter().chain(recent).find(|id| {
            !self
                .local
                .image_previews
                .iter()
                .any(|(cached, _)| cached == id)
        }) else {
            return;
        };
        let Ok(job) = service.store_mut().image_preview_job(id) else {
            return;
        };
        self.local.image_preview_running = true;
        let generation = self.local.image_preview_generation;
        let task = cx.background_executor().spawn(async move {
            let mut rgba = job()?;
            for pixel in rgba.pixels_mut() {
                pixel.0.swap(0, 2); // GPUI consumes BGRA frames.
            }
            Some(Arc::new(RenderImage::new([image::Frame::new(rgba)])))
        });
        cx.spawn(async move |this, cx| {
            let image = task.await;
            let _ = this.update(cx, |this, cx| {
                this.local.image_preview_running = false;
                if generation == this.local.image_preview_generation
                    && this.local.clipboard.as_ref().is_some_and(|service| {
                        let state = service.state();
                        !state.locked
                            && !state.private_mode
                            && service.items().iter().any(|item| item.id == id)
                    })
                {
                    if this.local.image_previews.len() == 6
                        && let Some((_, Some(evicted))) = this.local.image_previews.pop_front()
                    {
                        cx.drop_image(evicted, None);
                    }
                    this.local.image_previews.push_back((id, image));
                }
                if matches!(this.local.mode.as_ref(), Some(FeatureMode::Clipboard(mode))
                    if mode.selected().is_some_and(|row| row.id == id))
                {
                    this.load_clipboard_preview(cx);
                    cx.notify();
                }
                this.warm_image_previews(cx);
            });
        })
        .detach();
    }

    fn cache_link_preview(&mut self, url: String, preview: LinkPreview) {
        // Bound session memory; previews are convenience data, not history.
        if self.local.link_cache.len() >= 32 && !self.local.link_cache.contains_key(&url) {
            let eviction = self
                .local
                .link_cache
                .keys()
                .find(|key| !self.local.link_loading.contains(*key))
                .cloned();
            if let Some(eviction) = eviction {
                self.local.link_cache.remove(&eviction);
            }
        }
        self.local.link_cache.insert(url, preview);
    }

    fn start_link_preview_fetch(&mut self, url: String, cx: &mut Context<Self>) {
        if self.local.link_loading.contains(&url)
            || self.local.link_cache.get(&url).is_some_and(|preview| {
                preview
                    .retry_after
                    .is_none_or(|retry| retry > Instant::now())
            })
            || self.local.link_loading.len() >= 8
        {
            return;
        }
        self.local.link_loading.insert(url.clone());
        let (sender, receiver) = async_channel::bounded(3);
        let worker_url = url.clone();
        std::thread::spawn(move || {
            let mut send = |stage| {
                let _ = sender.send_blocking(Ok(stage));
            };
            if let Err(error) = crate::link_preview::fetch(&worker_url, &mut send) {
                let _ = sender.send_blocking(Err(error));
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok(result) = receiver.recv().await {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(crate::link_preview::LinkStage::Metadata(metadata)) => {
                            this.cache_link_preview(
                                url.clone(),
                                link_preview_from_metadata(metadata),
                            );
                        }
                        Ok(crate::link_preview::LinkStage::Images(images)) => {
                            if let Some(preview) = this.local.link_cache.get_mut(&url) {
                                if images.image.is_some() {
                                    preview.image = images.image;
                                }
                                if images.favicon.is_some() {
                                    preview.favicon = images.favicon;
                                }
                                if images.artwork_failed {
                                    preview.retry_after =
                                        Some(Instant::now() + Duration::from_secs(10));
                                }
                            }
                        }
                        Err(error) => {
                            this.cache_link_preview(url.clone(), LinkPreview::failed(error));
                        }
                    }
                    if let Some(FeatureMode::Clipboard(mode)) = this.local.mode.as_mut()
                        && let Some(preview) = mode.preview_mut()
                        && preview.url.as_deref() == Some(url.as_str())
                    {
                        preview.link = this.local.link_cache.get(&url).cloned();
                        cx.notify();
                    }
                });
            }
            let _ = this.update(cx, |this, cx| {
                this.local.link_loading.remove(&url);
                let pending = match this.local.mode.as_ref() {
                    Some(FeatureMode::Clipboard(mode)) => mode
                        .preview()
                        .and_then(|preview| preview.url.clone())
                        .filter(|pending| pending != &url),
                    _ => None,
                };
                if let Some(pending) = pending {
                    this.start_link_preview_fetch(pending, cx);
                }
            });
        })
        .detach();
    }

    /// Prefetches a small, bounded set of visible link previews so selecting a
    /// different row does not start from a cold network request.
    pub(crate) fn prefetch_visible_links(&mut self, cx: &mut Context<Self>) {
        let urls: Vec<String> = match self.local.mode.as_ref() {
            Some(FeatureMode::Clipboard(mode)) => {
                let selected = mode
                    .selected()
                    .filter(|row| row.kind == ClipboardKind::Link)
                    .and_then(|row| row.url.clone());
                let mut urls = Vec::new();
                if let Some(url) = selected {
                    urls.push(url);
                }
                for url in mode
                    .visible_rows()
                    .filter(|row| row.kind == ClipboardKind::Link)
                    .filter_map(|row| row.url.clone())
                {
                    if urls.len() >= 8 {
                        break;
                    }
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
                urls
            }
            _ => return,
        };
        for url in urls {
            if self.local.link_loading.len() >= 8 {
                break;
            }
            self.start_link_preview_fetch(url, cx);
        }
    }

    /// Whether the clipboard action menu is open.
    pub(crate) fn clipboard_menu_open(&self) -> bool {
        self.local.clipboard_menu.is_some()
    }

    /// Closes the type dropdown and action menu. Returns whether anything was
    /// open.
    pub(crate) fn close_clipboard_overlays(&mut self) -> bool {
        let was_open = self.local.clipboard_menu.is_some() || self.local.clipboard_type_open;
        self.local.clipboard_menu = None;
        self.local.clipboard_type_open = false;
        was_open
    }

    /// Toggles the clipboard action menu.
    pub(crate) fn toggle_clipboard_menu(&mut self) {
        self.local.clipboard_type_open = false;
        self.local.clipboard_menu = if self.local.clipboard_menu.is_some() {
            None
        } else {
            Some(0)
        };
    }

    /// Current action-menu entries and labels.
    pub(crate) fn clipboard_menu_items(&self) -> Vec<(ClipboardMenuAction, &'static str)> {
        let (pinned, filter) = match self.local.mode.as_ref() {
            Some(FeatureMode::Clipboard(mode)) => (
                mode.selected().is_some_and(|row| row.pinned),
                mode.type_filter(),
            ),
            _ => (false, ClipboardTypeFilter::All),
        };
        let (paused, private) = self
            .local
            .clipboard
            .as_ref()
            .map(|service| {
                let state = service.state();
                (state.paused, state.private_mode)
            })
            .unwrap_or((false, false));
        vec![
            (ClipboardMenuAction::CopyAndClose, "Copy and Close"),
            (ClipboardMenuAction::Copy, "Copy"),
            (
                ClipboardMenuAction::Pin,
                if pinned { "Unpin" } else { "Pin" },
            ),
            (ClipboardMenuAction::Delete, "Delete"),
            (ClipboardMenuAction::Clear, "Clear history"),
            (
                ClipboardMenuAction::Pause,
                if paused {
                    "Resume capture"
                } else {
                    "Pause capture"
                },
            ),
            (
                ClipboardMenuAction::Private,
                if private {
                    "Private mode: on"
                } else {
                    "Private mode: off"
                },
            ),
            (ClipboardMenuAction::CycleType, filter_match_label(filter)),
            (ClipboardMenuAction::Refresh, "Refresh"),
        ]
    }

    /// Moves the action-menu selection.
    pub(crate) fn clipboard_menu_navigate(&mut self, delta: i32) {
        let len = self.clipboard_menu_items().len();
        let Some(selected) = self.local.clipboard_menu.as_mut() else {
            return;
        };
        if len == 0 {
            return;
        }
        let next = (*selected as i64 + i64::from(delta)).clamp(0, (len - 1) as i64);
        *selected = next as usize;
    }

    /// Executes the highlighted action-menu entry.
    pub(crate) fn execute_clipboard_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.local.clipboard_menu else {
            return;
        };
        let Some((action, _)) = self.clipboard_menu_items().get(selected).copied() else {
            return;
        };
        self.local.clipboard_menu = None;
        self.execute_clipboard_action(action, window, cx);
    }

    /// Whether a snippet or script action menu is open.
    pub(crate) fn feature_menu_open(&self) -> bool {
        self.local.snippet_menu.is_some() || self.local.script_menu.is_some()
    }

    /// Whether a create/edit form owns the keyboard.
    pub(crate) fn form_open(&self) -> bool {
        self.local.form.is_some()
    }

    /// Closes a feature form and any feature action menu.
    pub(crate) fn close_feature_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let had_form = self.local.form.take().is_some();
        let had_menu =
            self.local.snippet_menu.take().is_some() | self.local.script_menu.take().is_some();
        if had_form {
            for input in &self.form_inputs {
                input.update(cx, |input, cx| input.clear(window, cx));
            }
            compat::focus(window, &self.input.focus_handle(cx), cx);
            self.status = "Edit cancelled".to_owned();
            self.sync_mode_status();
        }
        had_form || had_menu
    }

    /// Toggles the action menu for the active feature.
    pub(crate) fn toggle_feature_menu(&mut self) {
        if self.form_open() {
            self.status = "Save or cancel the editor first".to_owned();
            self.sync_mode_status();
            return;
        }
        match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Clipboard) => self.toggle_clipboard_menu(),
            Some(FeatureKind::Snippets) => {
                self.local.snippet_menu = if self.local.snippet_menu.is_some() {
                    None
                } else {
                    Some(0)
                };
            }
            Some(FeatureKind::Scripts) => {
                self.local.script_menu = if self.local.script_menu.is_some() {
                    None
                } else {
                    Some(0)
                };
            }
            _ => {}
        }
    }

    /// Moves the open snippet/script action menu.
    pub(crate) fn feature_menu_navigate(&mut self, delta: i32) {
        let len = match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Snippets) => self.snippet_menu_items().len(),
            Some(FeatureKind::Scripts) => self.script_menu_items().len(),
            _ => return,
        };
        if len == 0 {
            return;
        }
        let slot = match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Snippets) => self.local.snippet_menu.as_mut(),
            Some(FeatureKind::Scripts) => self.local.script_menu.as_mut(),
            _ => None,
        };
        if let Some(selected) = slot {
            *selected = ((*selected as i64 + i64::from(delta)).clamp(0, (len - 1) as i64)) as usize;
        }
    }

    pub(crate) fn snippet_menu_items(&self) -> Vec<(SnippetMenuAction, &'static str)> {
        vec![
            (SnippetMenuAction::Insert, "Insert"),
            (SnippetMenuAction::Copy, "Copy"),
            (SnippetMenuAction::Edit, "Edit"),
            (SnippetMenuAction::Duplicate, "Duplicate"),
            (SnippetMenuAction::New, "New Snippet"),
            (
                SnippetMenuAction::NewFromClipboard,
                "New Snippet from Clipboard",
            ),
            (SnippetMenuAction::Delete, "Delete"),
        ]
    }

    pub(crate) fn script_menu_items(&self) -> Vec<(ScriptMenuAction, &'static str)> {
        let running = matches!(self.local.mode.as_ref(), Some(FeatureMode::Scripts(mode)) if mode.is_running());
        vec![
            (
                ScriptMenuAction::Run,
                if running { "Cancel Run" } else { "Run" },
            ),
            (ScriptMenuAction::Edit, "Edit"),
            (ScriptMenuAction::Duplicate, "Duplicate"),
            (ScriptMenuAction::New, "New Script"),
            (ScriptMenuAction::ClearConsole, "Clear Output"),
            (ScriptMenuAction::Delete, "Delete"),
        ]
    }

    pub(crate) fn execute_feature_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Snippets) => {
                let Some(selected) = self.local.snippet_menu.take() else {
                    return;
                };
                let Some((action, _)) = self.snippet_menu_items().get(selected).copied() else {
                    return;
                };
                self.execute_snippet_menu(action, window, cx);
            }
            Some(FeatureKind::Scripts) => {
                let Some(selected) = self.local.script_menu.take() else {
                    return;
                };
                let Some((action, _)) = self.script_menu_items().get(selected).copied() else {
                    return;
                };
                self.execute_script_menu(action, window, cx);
            }
            _ => {}
        }
    }

    fn sync_mode_status(&mut self) {
        let status = self.status.clone();
        match self.local.mode.as_mut() {
            Some(FeatureMode::Snippets(mode)) => mode.set_status(status),
            Some(FeatureMode::Scripts(mode)) => mode.set_status(status),
            _ => {}
        }
    }

    fn execute_snippet_menu(
        &mut self,
        action: SnippetMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = match self.local.mode.as_ref() {
            Some(FeatureMode::Snippets(mode)) => mode.selected_row().cloned(),
            _ => None,
        };
        match action {
            SnippetMenuAction::Insert => {
                if let Some(row) = row
                    && self.insert_snippet(&row.id, cx)
                {
                    self.finish_quick_action(window, cx);
                }
            }
            SnippetMenuAction::Copy => {
                if let Some(row) = row
                    && self.copy_snippet(&row.id, cx)
                {
                    self.finish_quick_action(window, cx);
                }
            }
            SnippetMenuAction::Edit => {
                if let Some(row) = row {
                    self.open_snippet_form(Some(row), false, window, cx);
                }
            }
            SnippetMenuAction::Duplicate => {
                if let Some(row) = row {
                    self.open_snippet_form(Some(row), true, window, cx);
                }
            }
            SnippetMenuAction::New => self.open_snippet_form(None, false, window, cx),
            SnippetMenuAction::NewFromClipboard => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .unwrap_or_default();
                if text.trim().is_empty() {
                    self.status = "Clipboard does not contain text".to_owned();
                } else {
                    self.open_snippet_form(None, false, window, cx);
                    if let Some(form) = self.local.form.as_mut() {
                        let name = text
                            .lines()
                            .find(|line| !line.trim().is_empty())
                            .unwrap_or("Clipboard Snippet")
                            .trim()
                            .chars()
                            .take(80)
                            .collect::<String>();
                        form.values =
                            vec![name, String::new(), String::new(), escape_newlines(&text)];
                    }
                    self.populate_form_inputs(window, cx);
                    self.status = "Snippet editor".to_owned();
                    self.sync_mode_status();
                }
            }
            SnippetMenuAction::Delete => {
                if let Some(row) = row {
                    self.delete_snippet_id(&row.id, cx);
                    self.refresh_snippet_mode();
                }
            }
        }
        self.sync_mode_status();
    }

    fn execute_script_menu(
        &mut self,
        action: ScriptMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = match self.local.mode.as_ref() {
            Some(FeatureMode::Scripts(mode)) => mode.selected_row().cloned(),
            _ => None,
        };
        match action {
            ScriptMenuAction::Run => {
                let running = matches!(
                    self.local.mode.as_ref(),
                    Some(FeatureMode::Scripts(mode)) if mode.is_running()
                );
                if running {
                    if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut()
                        && let Some(ScriptIntent::Cancel { run }) =
                            mode.apply_action(ScriptAction::Cancel)
                    {
                        self.cancel_script(run, cx);
                    }
                } else if let Some(row) = row {
                    self.run_script(&row.id, cx);
                }
            }
            ScriptMenuAction::Edit => {
                if let Some(row) = row {
                    self.open_script_form(Some(row), false, window, cx);
                }
            }
            ScriptMenuAction::Duplicate => {
                if let Some(row) = row {
                    self.open_script_form(Some(row), true, window, cx);
                }
            }
            ScriptMenuAction::New => self.open_script_form(None, false, window, cx),
            ScriptMenuAction::ClearConsole => {
                if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut() {
                    mode.clear_console();
                    self.status = "Script output cleared".to_owned();
                }
            }
            ScriptMenuAction::Delete => {
                if let Some(row) = row {
                    self.delete_script_id(&row.id, cx);
                }
            }
        }
        self.sync_mode_status();
        cx.notify();
    }

    /// Opens the snippet editor, prefilled for edit/duplicate.
    pub(crate) fn open_snippet_form(
        &mut self,
        row: Option<SnippetRow>,
        duplicate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, values) = match row {
            None => (
                FormKind::Snippet {
                    id: None,
                    duplicate: false,
                },
                vec![String::new(), String::new(), String::new(), String::new()],
            ),
            Some(row) => {
                let name = if duplicate {
                    format!("{} Copy", row.name)
                } else {
                    row.name.clone()
                };
                (
                    FormKind::Snippet {
                        id: (!duplicate).then_some(row.id),
                        duplicate,
                    },
                    vec![
                        name,
                        row.keyword.unwrap_or_default(),
                        row.tags.join(", "),
                        escape_newlines(&row.body),
                    ],
                )
            }
        };
        self.local.snippet_menu = None;
        self.local.script_menu = None;
        self.local.form = Some(FeatureForm {
            kind,
            values,
            focus: 0,
            error: None,
        });
        self.populate_form_inputs(window, cx);
        self.status = "Snippet editor".to_owned();
        self.sync_mode_status();
        cx.notify();
    }

    /// Opens the script editor, prefilled for edit/duplicate.
    pub(crate) fn open_script_form(
        &mut self,
        row: Option<ScriptRow>,
        duplicate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = row.as_ref().and_then(|row| {
            ScriptId::new(row.id.clone())
                .ok()
                .and_then(|id| self.local.scripts.as_ref()?.library().get(&id).cloned())
        });
        let (kind, values) = match (row, existing) {
            (Some(row), Some(script)) => {
                let name = if duplicate {
                    format!("{} Copy", script.name)
                } else {
                    script.name.clone()
                };
                (
                    FormKind::Script {
                        id: (!duplicate).then_some(row.id),
                        duplicate,
                    },
                    vec![
                        name,
                        script.keyword.unwrap_or_default(),
                        script.program,
                        quote_arguments(&script.args),
                        script
                            .cwd
                            .as_ref()
                            .map(|path| path.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        escape_newlines(&script.description),
                    ],
                )
            }
            (Some(row), None) => (
                FormKind::Script {
                    id: (!duplicate).then_some(row.id),
                    duplicate,
                },
                vec![
                    if duplicate {
                        format!("{} Copy", row.name)
                    } else {
                        row.name.clone()
                    },
                    row.keyword.clone().unwrap_or_default(),
                    row.program.clone(),
                    String::new(),
                    String::new(),
                    escape_newlines(&row.description),
                ],
            ),
            (None, _) => (
                FormKind::Script {
                    id: None,
                    duplicate: false,
                },
                vec![
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ],
            ),
        };
        self.local.snippet_menu = None;
        self.local.script_menu = None;
        self.local.form = Some(FeatureForm {
            kind,
            values,
            focus: 0,
            error: None,
        });
        self.populate_form_inputs(window, cx);
        self.status = "Script editor".to_owned();
        self.sync_mode_status();
        cx.notify();
    }

    fn populate_form_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.local.form.as_ref() else {
            return;
        };
        let values = form.values.clone();
        let placeholders = form.placeholders().to_vec();
        let focus = form.focus;
        for (index, input) in self.form_inputs.iter().enumerate() {
            let value = values.get(index).cloned().unwrap_or_default();
            let placeholder = placeholders
                .get(index)
                .copied()
                .unwrap_or("Field")
                .to_owned();
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, cx);
                input.set_value(&value, window, cx);
            });
        }
        if let Some(input) = self.form_inputs.get(focus) {
            compat::focus(window, &input.focus_handle(cx), cx);
        }
    }

    pub(crate) fn on_form_field_changed(
        &mut self,
        index: usize,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.local.form.as_mut()
            && let Some(slot) = form.values.get_mut(index)
        {
            *slot = value.to_owned();
            cx.notify();
        }
    }

    /// Moves focus between form fields with Tab/Shift+Tab.
    pub(crate) fn form_move_focus(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.local.form.as_mut() else {
            return;
        };
        let count = form.field_count();
        if count == 0 {
            return;
        }
        form.focus = if forward {
            (form.focus + 1) % count
        } else {
            (form.focus + count - 1) % count
        };
        let focus = form.focus;
        if let Some(input) = self.form_inputs.get(focus) {
            compat::focus(window, &input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Saves the open form. On validation failure the form stays open.
    pub(crate) fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.local.form.clone() else {
            return;
        };
        let result = match &form.kind {
            FormKind::Snippet { id, .. } => self.save_snippet_form(&form, id.as_deref(), cx),
            FormKind::Script { id, .. } => self.save_script_form(&form, id.as_deref()),
        };
        match result {
            Ok(()) => {
                self.local.form = None;
                for input in &self.form_inputs {
                    input.update(cx, |input, cx| input.clear(window, cx));
                }
                compat::focus(window, &self.input.focus_handle(cx), cx);
                self.refresh_snippet_mode();
                self.refresh_script_mode();
                self.rebuild_feature_providers();
                self.status = match form.kind {
                    FormKind::Snippet { id: Some(_), .. } => "Snippet updated".to_owned(),
                    FormKind::Snippet { id: None, .. } => "Snippet created".to_owned(),
                    FormKind::Script { id: Some(_), .. } => "Script updated".to_owned(),
                    FormKind::Script { id: None, .. } => "Script created".to_owned(),
                };
                self.sync_mode_status();
            }
            Err(error) => {
                if let Some(open) = self.local.form.as_mut() {
                    open.error = Some(error.clone());
                }
                self.status = error;
                self.sync_mode_status();
            }
        }
        cx.notify();
    }

    fn save_snippet_form(
        &mut self,
        form: &FeatureForm,
        id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let name = form.values.first().map_or("", String::as_str).trim();
        let body = unescape_newlines(form.values.get(3).map_or("", String::as_str));
        if name.is_empty() || body.trim().is_empty() {
            return Err("A snippet name and body are required".to_owned());
        }
        let keyword = form
            .values
            .get(1)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let tags: Vec<String> = form
            .values
            .get(2)
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let draft = crate::views::snippets::SnippetDraft {
            name: name.to_owned(),
            keyword: keyword.unwrap_or_default(),
            body,
            tags: tags.join(", "),
        };
        match id {
            Some(id) => self.update_snippet(id, &draft, cx),
            None => self.create_snippet_from_draft(&draft, cx),
        }
    }

    fn save_script_form(&mut self, form: &FeatureForm, id: Option<&str>) -> Result<(), String> {
        let name = form.values.first().map_or("", String::as_str).trim();
        let program = form.values.get(2).map_or("", String::as_str).trim();
        if name.is_empty() || program.is_empty() {
            return Err("A script name and program are required".to_owned());
        }
        let keyword = form
            .values
            .get(1)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let args = split_arguments(form.values.get(3).map_or("", String::as_str));
        let cwd = form
            .values
            .get(4)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from);
        let description = unescape_newlines(form.values.get(5).map_or("", String::as_str));
        let Some(driver) = self.driver.as_ref() else {
            return Err("Storage is not available".to_owned());
        };
        let Some(service) = self.local.scripts.as_mut() else {
            return Err("Script library is not available".to_owned());
        };
        match id {
            Some(id) => {
                let script_id = ScriptId::new(id.to_owned()).map_err(|error| error.to_string())?;
                let mut script = service
                    .library()
                    .get(&script_id)
                    .cloned()
                    .ok_or_else(|| "Script was not found".to_owned())?;
                script.name = name.to_owned();
                script.keyword = keyword;
                script.program = program.to_owned();
                script.args = args;
                script.cwd = cwd;
                script.description = description;
                script.validate().map_err(|error| error.to_string())?;
                service
                    .update(driver, script)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            }
            None => service
                .create_with(
                    driver,
                    name,
                    keyword,
                    program,
                    args,
                    cwd,
                    description,
                    unix_now(),
                )
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    }

    fn finish_quick_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(windows, target_os = "macos"))]
        {
            if self.hotkey_registered() {
                self.dismiss(true, window, cx);
            }
            if self.visible {
                window.minimize_window();
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (window, cx);
        }
    }

    fn execute_clipboard_action(
        &mut self,
        action: ClipboardMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ClipboardMenuAction::CopyAndClose => {
                self.feature_activate(window, cx);
            }
            ClipboardMenuAction::Copy => {
                self.feature_copy(window, cx);
            }
            ClipboardMenuAction::Pin => {
                let action = match self.local.mode.as_mut() {
                    Some(FeatureMode::Clipboard(mode)) => mode.toggle_pin(),
                    _ => None,
                };
                if let Some(ClipboardAction::Pin { id, pinned }) = action {
                    if let Some(service) = self.local.clipboard.as_mut() {
                        let _ = service.pin(id, pinned);
                    }
                    self.refresh_clipboard_rows("", cx);
                    self.rebuild_feature_providers();
                }
                cx.notify();
            }
            ClipboardMenuAction::Delete => {
                let action = match self.local.mode.as_mut() {
                    Some(FeatureMode::Clipboard(mode)) => mode.delete_selected(),
                    _ => None,
                };
                if let Some(ClipboardAction::Delete { id }) = action {
                    self.delete_clipboard_item(id);
                    self.refresh_clipboard_rows("", cx);
                    self.rebuild_feature_providers();
                }
                cx.notify();
            }
            ClipboardMenuAction::Clear => {
                if let Some(service) = self.local.clipboard.as_mut() {
                    let _ = service.clear();
                }
                self.refresh_clipboard_rows("", cx);
                self.rebuild_feature_providers();
                cx.notify();
            }
            ClipboardMenuAction::Pause => {
                let paused = self
                    .local
                    .clipboard
                    .as_ref()
                    .is_some_and(|service| service.state().paused);
                if let Some(service) = self.local.clipboard.as_mut() {
                    service.set_paused(!paused);
                }
                self.persist_clipboard_flag(SettingKey::ClipboardPaused, !paused);
                self.refresh_clipboard_rows("", cx);
                self.rebuild_feature_providers();
                cx.notify();
            }
            ClipboardMenuAction::Private => {
                let private = self
                    .local
                    .clipboard
                    .as_ref()
                    .is_some_and(|service| service.state().private_mode);
                if let Some(service) = self.local.clipboard.as_mut() {
                    service.set_private_mode(!private);
                }
                self.persist_clipboard_flag(SettingKey::ClipboardPrivate, !private);
                self.refresh_clipboard_rows("", cx);
                self.rebuild_feature_providers();
                cx.notify();
            }
            ClipboardMenuAction::CycleType => {
                self.cycle_clipboard_type_filter(cx);
                cx.notify();
            }
            ClipboardMenuAction::Refresh => {
                self.clear_image_previews(cx);
                self.local
                    .link_cache
                    .retain(|url, _| self.local.link_loading.contains(url));
                self.refresh_clipboard_rows("", cx);
                self.rebuild_feature_providers();
                cx.notify();
            }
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
    pub(crate) fn feature_copy(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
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
                    self.clipboard_action(id, window, cx);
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
                    self.copy_clipboard_and_close(id, window, cx);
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match command.id.namespace() {
            "clipboard" => match command.id.local().parse::<u64>() {
                Ok(id) => {
                    self.clipboard_action(id, window, cx);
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

    fn activate_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.feature_query();
        let command = query.trim().to_ascii_lowercase();
        match command.as_str() {
            "clear" => {
                if let Some(service) = self.local.clipboard.as_mut() {
                    match service.clear() {
                        Ok(count) => {
                            self.status = format!("Cleared {count} clipboard item(s)");
                            self.refresh_clipboard_rows("", cx);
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
                self.refresh_clipboard_rows("", cx);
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
                self.refresh_clipboard_rows("", cx);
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
                self.refresh_clipboard_rows("", cx);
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
                self.refresh_clipboard_rows("", cx);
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
            self.refresh_clipboard_rows("", cx);
            self.rebuild_feature_providers();
            cx.notify();
            return;
        }
        let action = match self.local.mode.as_mut() {
            Some(FeatureMode::Clipboard(mode)) => mode.activate(),
            _ => None,
        };
        if let Some(ClipboardAction::CopyAndClose { id }) = action {
            self.copy_clipboard_and_close(id, window, cx);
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

    fn copy_clipboard_and_close(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if !self.clipboard_action(id, window, cx) {
            return;
        }
        if self.hotkey_registered() {
            self.dismiss(true, window, cx);
        }
        if self.visible {
            window.minimize_window();
        }
    }

    fn clipboard_action(&mut self, id: u64, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(service) = self.local.clipboard.as_mut() else {
            return false;
        };
        let store = service.store_mut();
        let copied = store
            .decrypt_item(id)
            .map_err(|error| error.to_string())
            .and_then(|item| {
                #[cfg(windows)]
                {
                    copy_history_content(window, &item.content)
                }
                #[cfg(not(windows))]
                {
                    let _ = window;
                    if let ClipboardContent::Text(text) = &item.content {
                        store.expect_replayed_text(text);
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        Ok(())
                    } else {
                        Err("copying this format is unsupported on this platform".to_owned())
                    }
                }
            });
        let mut close = false;
        self.status = match copied {
            Ok(()) => match store.record_copy(id, unix_now()) {
                Ok(_) => {
                    close = true;
                    let query = self.feature_query();
                    self.refresh_clipboard_rows(&query, cx);
                    self.rebuild_feature_providers();
                    if let Ok(command_id) = CommandId::from_parts("clipboard", id.to_string()) {
                        self.engine.record_use(&command_id);
                    }
                    "Clipboard item copied — paste manually".to_owned()
                }
                Err(error) => format!("Copied, but history could not be updated: {error}"),
            },
            Err(error) => format!("Clipboard copy failed: {error}"),
        };
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_status(ClipboardStatus::Message(self.status.clone()));
        }
        cx.notify();
        close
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
            Some(SnippetIntent::Insert { id }) => {
                if self.insert_snippet(&id, cx) {
                    self.finish_quick_action(window, cx);
                }
            }
            Some(SnippetIntent::Copy { id }) => {
                if self.copy_snippet(&id, cx) {
                    self.finish_quick_action(window, cx);
                }
            }
            Some(SnippetIntent::Delete { id }) => self.delete_snippet_id(&id, cx),
            Some(SnippetIntent::Create(draft)) => {
                let _ = self.create_snippet_from_draft(&draft, cx);
            }
            Some(SnippetIntent::Update { id, draft }) => {
                let _ = self.update_snippet(&id, &draft, cx);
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
    ) -> Result<(), String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("Storage is not available".to_owned());
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return Err("Snippet library is not available".to_owned());
        };
        let tags = draft.tag_list();
        let keyword = (!draft.keyword.trim().is_empty()).then(|| draft.keyword.trim().to_owned());
        let result = match service.create(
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
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        };
        cx.notify();
        result
    }

    fn update_snippet(
        &mut self,
        id: &str,
        draft: &crate::views::snippets::SnippetDraft,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Ok(id) = SnippetId::parse(id) else {
            return Err("Invalid snippet identity".to_owned());
        };
        let Some(driver) = self.driver.as_ref() else {
            return Err("Storage is not available".to_owned());
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return Err("Snippet library is not available".to_owned());
        };
        let tags = draft.tag_list();
        let keyword = (!draft.keyword.trim().is_empty()).then(|| draft.keyword.trim().to_owned());
        let result = match service.update(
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
                Ok(())
            }
            Err(error) => Err(error.to_string()),
        };
        self.sync_mode_status();
        cx.notify();
        result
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
        self.sync_mode_status();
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

    fn insert_snippet(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.paste_snippet(id, true, cx)
    }

    fn copy_snippet(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.paste_snippet(id, false, cx)
    }

    fn paste_snippet(&mut self, id: &str, insert: bool, cx: &mut Context<Self>) -> bool {
        let Ok(id) = SnippetId::parse(id) else {
            self.status = "Invalid snippet identity".to_owned();
            cx.notify();
            return false;
        };
        let Some(snippet) = self
            .local
            .snippets
            .as_ref()
            .and_then(|service| service.library().get(&id).cloned())
        else {
            self.status = "Snippet was not found".to_owned();
            cx.notify();
            return false;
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
        let succeeded = match outcome {
            Ok(Some(outcome)) => {
                self.status = self.status_for_outcome(&outcome, "Snippet");
                outcome.copied()
            }
            Ok(None) => false,
            Err(error) => {
                self.status = format!("Snippet action failed: {error}");
                false
            }
        };
        self.sync_mode_status();
        cx.notify();
        succeeded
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
        self.sync_mode_status();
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

#[cfg(windows)]
fn copy_history_content(window: &Window, content: &ClipboardContent) -> Result<(), String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err("launcher window handle is unavailable".to_owned());
    };
    match content {
        ClipboardContent::Text(text) => ansa_clipboard::write_clipboard_text(handle.hwnd, text),
        ClipboardContent::Image {
            bytes, encoding, ..
        } => ansa_clipboard::write_clipboard_image(handle.hwnd, bytes, *encoding),
        ClipboardContent::FileList(_) => return Err("file-list copy is not implemented".to_owned()),
    }
    .map_err(|error| error.to_string())
}

fn link_preview_from_metadata(metadata: crate::link_preview::LinkMetadata) -> LinkPreview {
    LinkPreview {
        title: metadata.title,
        description: metadata.description,
        site_name: metadata.site_name,
        image: None,
        favicon: None,
        status: LinkPreviewStatus::Ready,
        retry_after: None,
    }
}

/// Form fields are single-line, so newlines travel as `\n` escapes.
fn escape_newlines(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\n', "\\n")
}

pub(crate) fn unescape_newlines(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            output.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => output.push('\n'),
            Some('t') => output.push('\t'),
            Some('\\') => output.push('\\'),
            Some(other) => {
                output.push('\\');
                output.push(other);
            }
            None => output.push('\\'),
        }
    }
    output
}

/// Splits a command line into arguments, honouring single and double quotes
/// and backslash escapes without invoking a shell.
fn split_arguments(input: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\\' => match chars.peek().copied() {
                Some(next) if next.is_whitespace() || matches!(next, '"' | '\'' | '\\') => {
                    current.push(chars.next().expect("peeked character"));
                    started = true;
                }
                // Preserve Windows path separators. Backslash is only an
                // escape before whitespace, a quote or another backslash.
                _ => {
                    current.push('\\');
                    started = true;
                }
            },
            '"' | '\'' if quote.is_none() => {
                quote = Some(character);
                started = true;
            }
            '"' | '\'' if quote == Some(character) => {
                quote = None;
            }
            character if character.is_whitespace() && quote.is_none() => {
                if started {
                    arguments.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            character => {
                current.push(character);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}

fn quote_arguments(arguments: &[String]) -> String {
    arguments
        .iter()
        .map(|argument| {
            if argument.is_empty()
                || argument.chars().any(|character| {
                    character.is_whitespace() || matches!(character, '"' | '\'' | '\\')
                })
            {
                format!(
                    "\"{}\"",
                    argument.replace('\\', "\\\\").replace('"', "\\\"")
                )
            } else {
                argument.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn feature_placeholder(kind: FeatureKind) -> &'static str {
    match kind {
        FeatureKind::Clipboard => "Type to filter entries…",
        FeatureKind::Snippets => "Filter snippets…",
        FeatureKind::Scripts => "Filter scripts…",
        FeatureKind::Windows => "Filter windows…",
    }
}

fn filter_match_label(filter: ClipboardTypeFilter) -> &'static str {
    match filter {
        ClipboardTypeFilter::All => "Filter: All Types",
        ClipboardTypeFilter::Text => "Filter: Text",
        ClipboardTypeFilter::Link => "Filter: Link",
        ClipboardTypeFilter::Image => "Filter: Image",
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
            label: "alpha".into(),
            kind: ClipboardKind::Text,
            source: ansa_clipboard::SourceApp::new("Code"),
            format: "text".into(),
            summary: "5 characters".into(),
            characters: Some(5),
            dimensions: None,
            url: None,
            pinned: true,
            captured_at: 1,
            first_copied_at: 1,
            last_copied_at: 1,
            copy_count: 1,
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

    #[test]
    fn newline_escapes_round_trip_for_single_line_form_fields() {
        let body = "First line\nSecond\tline \\ literal";
        assert_eq!(unescape_newlines(&escape_newlines(body)), body);
        assert_eq!(unescape_newlines(r"a\nb"), "a\nb");
    }

    #[test]
    fn arguments_split_quotes_and_escapes_without_a_shell() {
        assert_eq!(
            split_arguments(r#"one "two words" 'three words' four\ five"#),
            vec!["one", "two words", "three words", "four five"]
        );
        assert_eq!(split_arguments(""), Vec::<String>::new());
        assert_eq!(split_arguments(r#""""#), vec![""]);
        assert_eq!(
            split_arguments(r"C:\temp\file.txt --flag"),
            vec![r"C:\temp\file.txt", "--flag"]
        );
        let arguments = vec![
            "two words".to_owned(),
            r"C:\temp\a b".to_owned(),
            "plain".to_owned(),
        ];
        assert_eq!(split_arguments(&quote_arguments(&arguments)), arguments);
    }

    #[test]
    fn forms_expose_the_expected_fields() {
        let snippet = FeatureForm {
            kind: FormKind::Snippet {
                id: None,
                duplicate: false,
            },
            values: vec![String::new(); 4],
            focus: 0,
            error: None,
        };
        assert_eq!(snippet.field_labels().len(), 4);
        assert!(snippet.is_snippet());
        assert_eq!(snippet.title(), "New Snippet");

        let script = FeatureForm {
            kind: FormKind::Script {
                id: Some("id".to_owned()),
                duplicate: false,
            },
            values: vec![String::new(); 6],
            focus: 0,
            error: None,
        };
        assert_eq!(script.field_labels().len(), 6);
        assert!(script.is_script());
        assert_eq!(script.title(), "Edit Script");
    }
}
