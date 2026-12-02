//! Local feature modes: clipboard history, snippets, scripts and windows.
//!
//! This module is the integration seam between the frozen provider/handler
//! contracts, the feature crates and the GPUI shell. It owns no rendering: the
//! shell asks for bounded row projections and routes activation back here.
//!
//! Every mode is explicit (`clipboard`, `snippets`, `scripts`, `windows`), so
//! the shell does not need a new `CommandKind` for UI navigation. Global search
//! still sees the same features through `ansa_alpha` providers.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use ansa_alpha::window_provider;
use ansa_alpha::{
    ScriptService, SnippetService, clipboard_provider, script_provider, snippet_provider,
};
use ansa_clipboard::{
    ClipboardContent, ClipboardService, InsertionConfig, InsertionOutcome, InsertionPolicy,
    InsertionTarget, TransactionPaste,
};
use ansa_domain::{Command, CommandId};
#[cfg(not(windows))]
use ansa_platform_api::window::perform_window_action;
use ansa_platform_api::window::{WindowAction, WindowInfo, list_windows};
use ansa_scripts::{RunId, ScriptEvent, ScriptId, ScriptLibrary, ScriptRunner};
use ansa_snippets::{PlaceholderContext, SnippetId, SnippetLibrary, expand_placeholders};
use ansa_storage::{SettingKey, SettingValue};
use ansa_ui_components::TextInput;
use gpui::{ClipboardItem, Context, Entity, Focusable, RenderImage, Window};

use crate::compat;
use crate::views::clipboard::{
    ClipboardAction, ClipboardKind, ClipboardMode, ClipboardPreview, ClipboardRow, ClipboardStatus,
    ClipboardTypeFilter, ImagePreview,
};
use crate::views::scripts::{
    ScriptAction, ScriptConsoleEvent, ScriptIntent, ScriptRow, ScriptsMode,
};
use crate::views::snippets::{SnippetIntent, SnippetMode, SnippetRow};
use crate::views::windows::{WindowMode, WindowRow};
#[cfg(windows)]
use ansa_platform_api::window::management::{self as window_management, Operation};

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
    Cancel,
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
    pub(crate) error_field: Option<usize>,
    pub(crate) tags: Vec<String>,
    original_values: Vec<String>,
    original_tags: Vec<String>,
    pub(crate) placeholder: Option<usize>,
    pub(crate) choosing_path: bool,
    confirming_discard: bool,
}

impl FeatureForm {
    fn new(kind: FormKind, values: Vec<String>, tags: Vec<String>, focus: usize) -> Self {
        Self {
            kind,
            original_values: values.clone(),
            original_tags: tags.clone(),
            values,
            tags,
            focus,
            error: None,
            error_field: None,
            placeholder: None,
            choosing_path: false,
            confirming_discard: false,
        }
    }

    fn dirty(&self) -> bool {
        self.values != self.original_values || self.tags != self.original_tags
    }

    fn effective_tags(&self) -> Vec<String> {
        distinct_tags(
            self.tags
                .iter()
                .cloned()
                .chain(pending_tags(&self.values[2])),
        )
    }

    fn validation(&self) -> Option<(usize, String)> {
        let [name, keyword, ..] = self.values.as_slice() else {
            return None;
        };
        if name.trim().is_empty() {
            return Some((0, "Enter a name.".into()));
        }
        let (max_name, max_keyword) = if self.is_snippet() {
            (
                ansa_snippets::MAX_NAME_CHARS,
                ansa_snippets::MAX_KEYWORD_CHARS,
            )
        } else {
            (
                ansa_scripts::MAX_NAME_CHARS,
                ansa_scripts::MAX_KEYWORD_CHARS,
            )
        };
        if name.trim().chars().count() > max_name {
            return Some((0, format!("Use {max_name} characters or fewer.")));
        }
        if keyword.trim().chars().count() > max_keyword {
            return Some((1, format!("Use {max_keyword} characters or fewer.")));
        }
        if self.is_snippet() {
            let body = &self.values[3];
            if body.trim().is_empty() {
                return Some((3, "Enter the text for this snippet.".into()));
            }
            if body.len() > ansa_snippets::MAX_BODY_BYTES {
                return Some((3, "This snippet exceeds the 32 KiB limit.".into()));
            }
            if keyword.trim().chars().any(char::is_whitespace) {
                return Some((1, "A snippet keyword cannot contain spaces.".into()));
            }
            let tags = self.effective_tags();
            if tags.len() > ansa_snippets::MAX_TAGS
                || tags.iter().any(|tag| {
                    tag.chars().count() > ansa_snippets::MAX_TAG_CHARS
                        || tag.chars().any(char::is_control)
                })
            {
                return Some((
                    2,
                    format!(
                        "Use up to {} tags of up to {} characters, without control characters.",
                        ansa_snippets::MAX_TAGS,
                        ansa_snippets::MAX_TAG_CHARS
                    ),
                ));
            }
        } else {
            let program = self.values[2].trim();
            if program.is_empty() {
                return Some((2, "Choose a program or enter its path.".into()));
            }
            if program.len() > ansa_scripts::MAX_PROGRAM_BYTES {
                return Some((2, "This program path is too long.".into()));
            }
            if let Err(error) = split_arguments(&self.values[3]) {
                return Some((3, error.into()));
            }
            if self.values[4].trim().len() > ansa_scripts::MAX_CWD_BYTES {
                return Some((4, "This working directory path is too long.".into()));
            }
            if self.values[5].chars().count() > ansa_scripts::MAX_DESCRIPTION_CHARS {
                return Some((
                    5,
                    format!(
                        "Use {} characters or fewer.",
                        ansa_scripts::MAX_DESCRIPTION_CHARS
                    ),
                ));
            }
        }
        None
    }

    pub(crate) fn tab_order(&self) -> &'static [usize] {
        if self.is_snippet() {
            &[3, 0, 1, 2]
        } else {
            &[2, 3, 4, 0, 1, 5]
        }
    }

    pub(crate) fn is_snippet(&self) -> bool {
        matches!(self.kind, FormKind::Snippet { .. })
    }

    pub(crate) fn title(&self) -> &'static str {
        match &self.kind {
            FormKind::Snippet {
                duplicate: true, ..
            } => "Duplicate Snippet",
            FormKind::Script {
                duplicate: true, ..
            } => "Duplicate Script",
            FormKind::Snippet { id: None, .. } => "Create Snippet",
            FormKind::Snippet { id: Some(_), .. } => "Edit Snippet",
            FormKind::Script { id: None, .. } => "Create Script",
            FormKind::Script { id: Some(_), .. } => "Edit Script",
        }
    }

    pub(crate) fn field_labels(&self) -> &'static [&'static str] {
        if self.is_snippet() {
            &["Name", "Keyword", "Tags", "Snippet"]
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
                "e.g. sig",
                "Add a tag…",
                "Enter the text you want to reuse…",
            ]
        } else {
            &[
                "Script name",
                "e.g. build",
                "Executable or script path",
                "e.g. --format \"plain text\"",
                "Inherit working directory",
                "Describe what this command does…",
            ]
        }
    }

    pub(crate) fn field_count(&self) -> usize {
        self.field_labels().len()
    }

    pub(crate) fn visible_lines(&self, index: usize) -> usize {
        match (self.is_snippet(), index) {
            (true, 3) => 6,
            (false, 3) => 4,
            (false, 5) => 5,
            _ => 1,
        }
    }
}

fn pending_tags(text: &str) -> impl Iterator<Item = String> {
    text.split(',')
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
}

fn distinct_tags(tags: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    tags.into_iter()
        .filter(|tag| seen.insert(tag.to_lowercase()))
        .collect()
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
            Self::Windows => "SWITCH WINDOWS",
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

    pub(crate) fn primary_label(self) -> &'static str {
        match self {
            Self::Clipboard => "Insert",
            Self::Snippets => "Insert",
            Self::Scripts => "Run",
            Self::Windows => "Focus",
        }
    }

    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::Clipboard => "Search clipboard history · Enter copies the selected entry",
            Self::Snippets => "Search snippets · Enter uses the selected snippet",
            Self::Scripts => "Search scripts · Enter runs the selected script",
            Self::Windows => "Search by window title or application",
        }
    }
}

/// Splits an explicit feature prefix from the rest of the root query.
pub(crate) fn feature_prefix(query: &str) -> Option<(FeatureKind, &str)> {
    let (head, rest) = query.split_once(' ').unwrap_or((query, ""));
    if cfg!(any(windows, target_os = "linux", target_os = "macos"))
        && head.eq_ignore_ascii_case("window")
    {
        let (second, filter) = rest.split_once(' ').unwrap_or((rest, ""));
        // The settings command's title begins with the mode prefix; typing it
        // must execute the command rather than open an empty window browser.
        if rest.eq_ignore_ascii_case("management settings") {
            return None;
        }
        if second.eq_ignore_ascii_case("management") {
            return Some((FeatureKind::Windows, filter));
        }
        if cfg!(windows) && !rest.contains('|') {
            return None;
        }
    }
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
            Self::Windows(mode) => {
                let filter = if mode.catalog {
                    query
                } else {
                    query
                        .split_once('|')
                        .map_or(query, |(filter, _)| filter.trim())
                };
                mode.apply_query(filter);
            }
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
    clipboard_replay_running: bool,
    #[cfg(not(windows))]
    clipboard_capture_running: bool,
    #[cfg(not(windows))]
    clipboard_capture_generation: u64,
    pub(crate) runner: ScriptRunner,
    pub(crate) windows: Vec<WindowInfo>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    unix_window_commands: Vec<&'static str>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    unix_window_settings: ansa_alpha::window_settings::WindowSettings,
    #[cfg(target_os = "linux")]
    pub(crate) x11_placement_target:
        Option<ansa_platform_api::window::management::X11PlacementTarget>,
    #[cfg(target_os = "macos")]
    macos_placement_target: Option<u64>,
    #[cfg(windows)]
    window_snapshot_generation: u64,
    #[cfg(windows)]
    pub(crate) window_notice: Option<String>,
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub(crate) window_menu: Option<crate::window_surface::WindowMenu>,
    #[cfg(windows)]
    pub(crate) window_config: crate::window_editor::WindowConfig,
    pub(crate) insertion_target: Option<InsertionTarget>,
    #[cfg(windows)]
    pub(crate) invocation: u64,
    pub(crate) warning: Option<String>,
    pub(crate) script_poll: u64,
    parked_scripts: Option<ScriptsMode>,
    pub(crate) clipboard_menu: Option<usize>,
    pub(crate) clipboard_type_open: bool,
    pub(crate) snippet_menu: Option<usize>,
    pub(crate) script_menu: Option<usize>,
    feature_action_query: String,
    pub(crate) form: Option<FeatureForm>,
    form_generation: u64,
    pub(crate) collection_notice: Option<String>,
    notice_generation: u64,
    image_previews: VecDeque<(u64, Option<Arc<RenderImage>>)>,
    image_preview_running: bool,
    image_preview_generation: u64,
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
            clipboard_replay_running: false,
            #[cfg(not(windows))]
            clipboard_capture_running: false,
            #[cfg(not(windows))]
            clipboard_capture_generation: 0,
            runner: ScriptRunner::new(),
            windows: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            unix_window_commands: Vec::new(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            unix_window_settings: Default::default(),
            #[cfg(target_os = "linux")]
            x11_placement_target: None,
            #[cfg(target_os = "macos")]
            macos_placement_target: None,
            #[cfg(windows)]
            window_snapshot_generation: 0,
            #[cfg(windows)]
            window_notice: None,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            window_menu: None,
            #[cfg(windows)]
            window_config: Default::default(),
            insertion_target: None,
            #[cfg(windows)]
            invocation: 0,
            warning: None,
            script_poll: 0,
            parked_scripts: None,
            clipboard_menu: None,
            clipboard_type_open: false,
            snippet_menu: None,
            script_menu: None,
            feature_action_query: String::new(),
            form: None,
            form_generation: 0,
            collection_notice: None,
            notice_generation: 0,
            image_previews: VecDeque::new(),
            image_preview_running: false,
            image_preview_generation: 0,
            snippets_attempted: false,
            scripts_attempted: false,
            clipboard_attempted: false,
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) type UnixWindowTarget = u64;
#[cfg(target_os = "linux")]
pub(crate) type UnixWindowTarget = ansa_platform_api::window::management::X11PlacementTarget;

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn clipboard_rows(matches: &[ansa_clipboard::ClipboardMatch]) -> Vec<ClipboardRow> {
    matches
        .iter()
        .map(|hit| {
            let kind = match hit.item.format {
                ansa_clipboard::ClipboardFormat::Image => ClipboardKind::Image,
                ansa_clipboard::ClipboardFormat::FileList => ClipboardKind::Files,
                ansa_clipboard::ClipboardFormat::Text => ClipboardKind::from_text(&hit.preview),
            };
            let label = match kind {
                ClipboardKind::Image | ClipboardKind::Files => hit.item.summary.label(),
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
        #[cfg(windows)]
        self.registry
            .register_provider(ansa_alpha::configured_window_provider(
                &[],
                &self.local.window_config.settings,
            ));
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.rebuild_unix_window_provider();
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        self.registry
            .register_provider(window_provider(&self.local.windows));
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn remember_x11_placement_target(
        &mut self,
        capture: Option<ansa_platform_api::window::management::X11PlacementTarget>,
        commands: Vec<&'static str>,
        cx: &mut Context<Self>,
    ) {
        self.local.x11_placement_target = capture;
        self.set_unix_window_commands(commands, cx);
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn remember_macos_placement_target(&mut self, cx: &mut Context<Self>) {
        use ansa_platform_api::window::management::{
            capture_macos_placement_target, macos_command_ids,
        };
        self.local.macos_placement_target = capture_macos_placement_target().ok().flatten();
        self.set_unix_window_commands(macos_command_ids().unwrap_or_default(), cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn load_unix_window_settings(&mut self, cx: &mut Context<Self>) {
        if let Some(driver) = self.driver.as_ref() {
            match ansa_alpha::window_settings::WindowSettings::load(driver) {
                Ok((settings, _)) => self.local.unix_window_settings = settings,
                Err(error) => self.local.warning = Some(error),
            }
        }
        #[cfg(target_os = "macos")]
        self.set_unix_window_commands(
            ansa_platform_api::window::management::macos_command_ids().unwrap_or_default(),
            cx,
        );
        #[cfg(target_os = "linux")]
        {
            let probe = cx.background_executor().spawn(async {
                ansa_platform_api::window::management::x11_command_ids().unwrap_or_default()
            });
            cx.spawn(async move |this, cx| {
                let commands = probe.await;
                let _ = this.update(cx, |this, cx| this.set_unix_window_commands(commands, cx));
            })
            .detach();
        }
        self.rebuild_unix_window_provider();
        self.register_unix_window_shortcuts(cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn set_unix_window_commands(&mut self, commands: Vec<&'static str>, cx: &mut Context<Self>) {
        if commands != self.local.unix_window_commands {
            self.local.unix_window_commands = commands;
            self.rebuild_unix_window_provider();
            self.register_unix_window_shortcuts(cx);
            self.resync_search();
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn unix_operation(&self, id: &str) -> Option<ansa_platform_api::window::management::Operation> {
        let commands = &self.local.unix_window_commands;
        let settings = &self.local.unix_window_settings;
        (commands.contains(&id) || (!commands.is_empty() && settings.presets.contains_key(id)))
            .then(|| settings.operation(id))
            .flatten()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn register_unix_window_shortcuts(&mut self, cx: &mut Context<Self>) {
        use ansa_platform_api::hotkey::{HotkeyBinding, HotkeyRegistration};
        use std::time::{Duration, Instant};

        let configured = self
            .local
            .unix_window_settings
            .commands
            .iter()
            .filter(|(id, preferences)| {
                !preferences.hotkey.trim().is_empty() && self.unix_operation(id).is_some()
            })
            .map(|(id, preferences)| (id.clone(), preferences.hotkey.clone()))
            .collect::<Vec<_>>();
        self.native_host.window_shortcuts.clear();
        if configured.is_empty() {
            return;
        }

        let (sender, receiver) = async_channel::bounded(8);
        for (id, chord) in configured {
            let event_id = id.clone();
            let sender = sender.clone();
            let result = HotkeyBinding::parse(&chord).and_then(|binding| {
                HotkeyRegistration::register_binding(binding, move |event| {
                    let _ = sender.try_send((event_id.clone(), Instant::now(), event));
                })
            });
            match result {
                Ok(registration) => {
                    self.native_host.window_shortcuts.insert(id, registration);
                }
                Err(error) => {
                    self.local.warning = Some(format!("Window shortcut {chord} ({id}): {error}"))
                }
            }
        }
        cx.spawn(async move |this, cx| {
            while let Ok((id, time, event)) = receiver.recv().await {
                if time.elapsed() > Duration::from_secs(1) {
                    continue;
                }
                let request = this.update(cx, |this, _| {
                    if !this
                        .native_host
                        .window_shortcuts
                        .get(&id)
                        .is_some_and(|registration| registration.accepts(event))
                    {
                        return None;
                    }
                    Some((
                        this.unix_operation(&id)?,
                        this.local.unix_window_settings.placement_preferences(),
                    ))
                });
                match request {
                    Err(_) => break,
                    Ok(None) => {}
                    Ok(Some((operation, preferences))) => {
                        #[cfg(target_os = "macos")]
                        let result = {
                            use ansa_platform_api::window::management as backend;
                            backend::capture_macos_window_target().and_then(|target| {
                                backend::apply_macos_placement(
                                    target.ok_or_else(no_unix_target)?,
                                    operation,
                                    preferences,
                                )
                            })
                        };
                        #[cfg(target_os = "linux")]
                        let result = cx
                            .background_executor()
                            .spawn(async move {
                                use ansa_platform_api::window::management as backend;
                                let target = backend::capture_x11_placement_target()?
                                    .ok_or_else(no_unix_target)?;
                                backend::apply_x11_with_preferences(&target, operation, preferences)
                            })
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            this.notify_collection(window_outcome_message(result), cx)
                        });
                    }
                }
            }
        })
        .detach();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn rebuild_unix_window_provider(&mut self) {
        if let Some(FeatureMode::Windows(mode)) = &mut self.local.mode
            && mode.catalog
        {
            mode.configure_unix_catalog(
                &self.local.unix_window_commands,
                &self.local.unix_window_settings,
            );
        }
        self.registry
            .register_provider(ansa_alpha::unix_window_provider(
                &self.local.windows,
                &self.local.unix_window_commands,
                &self.local.unix_window_settings,
            ));
    }

    /// Refreshes the cached window snapshot used by the provider and mode.
    pub(crate) fn refresh_windows(&mut self) {
        if !cfg!(windows) {
            self.local.windows = list_windows().unwrap_or_default();
        }
    }

    #[cfg(windows)]
    fn load_window_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.smoke_fixture {
            return;
        }
        self.local.window_snapshot_generation =
            self.local.window_snapshot_generation.wrapping_add(1);
        let generation = self.local.window_snapshot_generation;
        let active = self
            .previous_target
            .as_ref()
            .map(window_management::target_id);
        let task = cx
            .background_executor()
            .spawn(async move { WindowMode::checked_snapshot(active) });
        cx.spawn(async move |this, cx| {
            let snapshot = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.local.window_snapshot_generation == generation
                    && let Some(FeatureMode::Windows(mode)) = &mut this.local.mode
                    && !mode.catalog
                {
                    mode.replace_snapshot(snapshot);
                    cx.notify();
                }
            });
        })
        .detach();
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

    /// Schedule a native clipboard observation outside the render path.
    pub(crate) fn poll_clipboard(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            let Some(service) = self.local.clipboard.as_mut() else {
                return;
            };
            let result = service.poll(unix_now());
            self.finish_clipboard_capture(result, cx);
        }
        #[cfg(not(windows))]
        {
            if self.local.clipboard_capture_running {
                return;
            }
            let Some(request) = self
                .local
                .clipboard
                .as_mut()
                .and_then(|service| service.store_mut().prepare_native_capture().ok())
            else {
                return;
            };
            self.local.clipboard_capture_running = true;
            let generation = self.local.clipboard_capture_generation;
            let task = cx
                .background_executor()
                .spawn(async move { request.read() });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.local.clipboard_capture_running = false;
                    if generation != this.local.clipboard_capture_generation {
                        return;
                    }
                    let result = match result {
                        Ok(Some(snapshot)) => {
                            let Some(service) = this.local.clipboard.as_mut() else {
                                return;
                            };
                            service
                                .store_mut()
                                .commit_native_capture(snapshot, unix_now())
                        }
                        Ok(None) => Ok(ansa_clipboard::CaptureReport::Duplicate),
                        Err(error) => Err(error),
                    };
                    this.finish_clipboard_capture(result, cx);
                });
            })
            .detach();
        }
    }

    fn finish_clipboard_capture(
        &mut self,
        result: Result<ansa_clipboard::CaptureReport, ansa_clipboard::ClipboardError>,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let mut stored = false;
        match result {
            Ok(ansa_clipboard::CaptureReport::Stored(_)) => {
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
            }
            Ok(_) => {}
            Err(error) => {
                self.local.warning = Some(format!("Clipboard capture: {error}"));
            }
        }
        if stored {
            self.load_clipboard_preview(cx);
            cx.notify();
        }
        self.warm_image_previews(cx);
    }

    /// Recomputes the feature mode from the root query.
    pub(crate) fn update_feature_mode(&mut self, cx: &mut Context<Self>) {
        let catalog = is_window_catalog(self.engine.query());
        #[cfg(windows)]
        if !catalog {
            self.local.window_config.editor = None;
        }
        let (kind, rest) = match feature_prefix(self.engine.query()) {
            Some(value) => value,
            None => {
                if self.local.mode.is_some() {
                    self.leave_feature_mode();
                    self.set_input_placeholder("Search apps and commands…", cx);
                }
                return;
            }
        };
        let rest = rest.to_owned();
        let switching = self.local.mode.as_ref().map(FeatureMode::kind) != Some(kind)
            || matches!(&self.local.mode, Some(FeatureMode::Windows(mode)) if mode.catalog != catalog);
        if switching {
            self.leave_feature_mode();
            self.local.clipboard_menu = None;
            self.local.clipboard_type_open = false;
            self.ensure_local_services();
            self.rebuild_feature_providers();
            self.local.mode = Some(self.open_feature_mode(kind));
            #[cfg(windows)]
            self.update_window_catalog();
            self.set_input_placeholder(feature_placeholder(kind), cx);
            #[cfg(windows)]
            if kind == FeatureKind::Windows && !catalog {
                self.load_window_snapshot(cx);
            }
        }
        if let Some(mode) = self.local.mode.as_mut() {
            mode.set_query(&rest);
        }
        self.reveal_collection_selection();
        if kind == FeatureKind::Clipboard {
            self.refresh_clipboard_rows(&rest, cx);
            self.warm_image_previews(cx);
        }
    }

    fn leave_feature_mode(&mut self) {
        if let Some(FeatureMode::Scripts(mode)) = self.local.mode.take() {
            self.local.parked_scripts = Some(mode);
        }
        self.local.snippet_menu = None;
        self.local.script_menu = None;
        self.local.form = None;
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if !is_window_catalog(self.engine.query()) {
            self.local.window_menu = None;
        }
    }

    #[cfg(windows)]
    pub(crate) fn update_window_catalog(&mut self) {
        if let Some(FeatureMode::Windows(mode)) = self.local.mode.as_mut() {
            let signals = self.engine.signals();
            mode.configure_catalog(&self.local.window_config.settings, |id| {
                CommandId::from_parts("window", id)
                    .ok()
                    .map_or(0, |id| signals.usage(&id))
            });
        }
    }

    pub(crate) fn feature_search_input(&self) -> &Entity<TextInput> {
        // Let a typed singular prefix become plural (script → scripts) before
        // moving focus to the collection filter.
        let query = self.engine.query();
        let collection = matches!(
            self.local.mode,
            Some(FeatureMode::Snippets(_) | FeatureMode::Scripts(_))
        );
        if collection && (query.contains(' ') || query.to_ascii_lowercase().ends_with('s')) {
            &self.collection_input
        } else {
            &self.input
        }
    }

    pub(crate) fn focus_feature_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        compat::focus(window, &self.feature_search_input().focus_handle(cx), cx);
    }

    pub(crate) fn filter_collection(&mut self, query: &str) {
        match self.local.mode.as_mut() {
            Some(FeatureMode::Snippets(mode)) if mode.query() != query => mode.apply_query(query),
            Some(FeatureMode::Scripts(mode)) if mode.query() != query => mode.apply_query(query),
            _ => return,
        }
        self.reveal_collection_selection();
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
            FeatureKind::Scripts => {
                let rows = self
                    .local
                    .scripts
                    .as_ref()
                    .map(|service| script_rows(service.library()))
                    .unwrap_or_default();
                let mut mode = self.local.parked_scripts.take().unwrap_or_default();
                mode.replace_rows(rows);
                FeatureMode::Scripts(mode)
            }
            FeatureKind::Windows => {
                let mode = WindowMode::open(is_window_catalog(self.engine.query()));
                #[cfg(not(windows))]
                let mode = {
                    let mut mode = mode;
                    mode.use_catalog_artwork(&self.native_entries);
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if mode.catalog {
                        mode.configure_unix_catalog(
                            &self.local.unix_window_commands,
                            &self.local.unix_window_settings,
                        );
                    }
                    mode
                };
                FeatureMode::Windows(mode)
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
        self.reveal_collection_selection();
        if matches!(
            self.local.mode.as_ref().map(FeatureMode::kind),
            Some(FeatureKind::Clipboard)
        ) {
            self.load_clipboard_preview(cx);
        }
    }

    fn reveal_collection_selection(&self) {
        if let Some(FeatureMode::Windows(mode)) = &self.local.mode {
            if let Some(index) = mode.rows().iter().position(|row| {
                mode.selected()
                    .is_some_and(|selected| selected.id == row.id)
            }) {
                self.collection_scroll.scroll_to_item(index);
            }
            return;
        }
        let selected = match self.local.mode.as_ref() {
            Some(FeatureMode::Snippets(mode)) => mode.selected_row().map(|_| mode.selected()),
            Some(FeatureMode::Scripts(mode)) => mode.selected_index(),
            _ => None,
        };
        if let Some(index) = selected {
            self.collection_scroll.scroll_to_item(index);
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
            image: ImagePreview::Unavailable,
        };
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_preview(Some(preview));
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
                image,
            }));
        }
        self.warm_image_previews(cx);
    }

    pub(crate) fn search_result_thumbnail(&self, command: &Command) -> Option<Arc<RenderImage>> {
        if command.search_role != ansa_domain::SearchRole::ClipboardImage {
            return None;
        }
        let id = command.id.local().parse::<u64>().ok()?;
        self.local
            .image_previews
            .iter()
            .find(|(cached, _)| *cached == id)?
            .1
            .clone()
    }

    pub(crate) fn warm_image_previews(&mut self, cx: &mut Context<Self>) {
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
        let search_images = self
            .engine
            .results()
            .iter()
            .filter(|command| {
                self.local.mode.is_none()
                    && command.search_role == ansa_domain::SearchRole::ClipboardImage
            })
            .filter_map(|command| command.id.local().parse::<u64>().ok())
            .take(3);
        let Some(id) = selected
            .into_iter()
            .chain(search_images)
            .chain(recent)
            .find(|id| {
                !self
                    .local
                    .image_previews
                    .iter()
                    .any(|(cached, _)| cached == id)
            })
        else {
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
                    cx.notify();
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
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if self.local.window_menu.is_some() {
            return true;
        }
        self.local.snippet_menu.is_some() || self.local.script_menu.is_some()
    }

    /// Whether a create/edit form owns the keyboard.
    pub(crate) fn form_open(&self) -> bool {
        self.local.form.is_some()
    }

    pub(crate) fn collection_ready(&self, snippet: bool) -> bool {
        self.smoke_fixture
            || (self.storage_error.is_none()
                && if snippet {
                    self.local.snippets.is_some()
                } else {
                    self.local.scripts.is_some()
                })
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
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        let had_menu = self.local.window_menu.take().is_some() | had_menu;
        if had_form {
            for input in &self.form_inputs {
                input.update(cx, |input, cx| input.clear(window, cx));
            }
            self.focus_feature_search(window, cx);
        }
        had_form || had_menu
    }

    pub(crate) fn cancel_collection_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_editor_exit(false, window, cx);
    }

    pub(crate) fn request_editor_exit(
        &mut self,
        quit: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) {
            return;
        }
        let Some(form) = self.local.form.as_mut() else {
            if quit {
                cx.quit();
            }
            return;
        };
        if form.choosing_path || form.confirming_discard {
            return;
        }
        if !form.dirty() {
            if quit {
                cx.quit();
            } else {
                self.close_feature_overlays(window, cx);
            }
            cx.notify();
            return;
        }
        form.confirming_discard = true;
        let generation = self.local.form_generation;
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            "Discard unsaved changes?",
            Some("Your changes to this draft will be lost."),
            &["Keep Editing", "Discard Changes"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let discard = answer.await == Ok(1);
            let _ = this.update_in(cx, |this, window, cx| {
                if this.local.form_generation != generation {
                    return;
                }
                if let Some(form) = this.local.form.as_mut() {
                    form.confirming_discard = false;
                    if discard {
                        if quit {
                            cx.quit();
                        } else {
                            this.close_feature_overlays(window, cx);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn notify_collection(&mut self, message: String, cx: &mut Context<Self>) {
        self.local.notice_generation = self.local.notice_generation.wrapping_add(1);
        let generation = self.local.notice_generation;
        self.local.collection_notice = Some(message);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.local.notice_generation == generation {
                    this.local.collection_notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Toggles the action menu for the active feature.
    pub(crate) fn toggle_feature_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form_open() || self.is_composing(cx) {
            return;
        }
        if self.feature_menu_open() {
            self.close_feature_overlays(window, cx);
            self.focus_feature_search(window, cx);
            return;
        }
        match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Clipboard) => self.toggle_clipboard_menu(),
            Some(FeatureKind::Snippets) => self.local.snippet_menu = Some(0),
            Some(FeatureKind::Scripts) => self.local.script_menu = Some(0),
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            Some(FeatureKind::Windows) => {
                if let Some(FeatureMode::Windows(mode)) = &self.local.mode
                    && !mode.catalog
                    && let Some(row) = mode.selected()
                {
                    #[cfg(target_os = "macos")]
                    let target = Some(row.id);
                    #[cfg(target_os = "linux")]
                    let target =
                        ansa_platform_api::window::management::capture_x11_window(row.id, row.pid)
                            .ok()
                            .flatten();
                    if let Some(target) = target {
                        self.local.window_menu = Some(crate::window_surface::WindowMenu::unix(
                            target,
                            row.title.clone(),
                            &self.local.unix_window_commands,
                        ));
                    } else {
                        self.notify_collection(
                            "Could not validate the selected window for native actions.".into(),
                            cx,
                        );
                    }
                }
            }
            #[cfg(windows)]
            Some(FeatureKind::Windows) => {
                if let Some(FeatureMode::Windows(mode)) = &self.local.mode
                    && let Some(row) = mode.selected()
                {
                    use crate::window_surface::WindowMenu;
                    if let Some(target) = mode.targets.get(&row.id).cloned() {
                        self.local.window_menu =
                            Some(WindowMenu::new(Some(target), row.title.clone()));
                    } else if !mode.catalog && self.smoke_fixture {
                        self.local.window_menu = Some(WindowMenu::new(None, row.title.clone()));
                    } else if let Some(id) = row.command_id.as_ref() {
                        let settings = &self.local.window_config.settings;
                        if window_management::command(id).is_some()
                            || settings.presets.contains_key(id)
                            || settings.layouts.contains_key(id)
                        {
                            let favorite = settings
                                .commands
                                .get(id)
                                .is_some_and(|entry| entry.favorite);
                            self.local.window_menu = Some(WindowMenu::command(
                                id.clone(),
                                row.title.clone(),
                                self.window_action_label().unwrap_or("Run"),
                                matches!(
                                    row.operation,
                                    Some(Operation::Tile(_) | Operation::Preset { .. })
                                ),
                                favorite,
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
        if self.feature_menu_open() {
            self.local.feature_action_query.clear();
            self.action_input
                .update(cx, |input, cx| input.clear(window, cx));
            compat::focus(window, &self.action_input.focus_handle(cx), cx);
        }
    }

    pub(crate) fn filter_feature_actions(&mut self, query: &str) {
        self.local.feature_action_query = query.trim().to_lowercase();
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if let Some(menu) = self.local.window_menu.as_mut() {
            menu.selected = 0;
            menu.scroll.scroll_to_item(0);
        }
        if let Some(index) = self
            .local
            .snippet_menu
            .as_mut()
            .or(self.local.script_menu.as_mut())
        {
            *index = 0;
        }
    }

    /// Moves the open snippet/script action menu.
    pub(crate) fn feature_menu_navigate(&mut self, delta: i32) {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if self.local.window_menu.is_some() {
            let len = self.window_menu_items().len();
            if let Some(menu) = self.local.window_menu.as_mut() {
                menu.selected = (menu.selected as i64 + i64::from(delta))
                    .clamp(0, len.saturating_sub(1) as i64)
                    as usize;
                menu.scroll.scroll_to_item(menu.selected);
            }
            return;
        }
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
        if !self.collection_ready(true) {
            return Vec::new();
        }
        let selected = matches!(self.local.mode.as_ref(), Some(FeatureMode::Snippets(mode)) if mode.selected_row().is_some());
        let mut items = Vec::new();
        if selected {
            items.extend([
                (SnippetMenuAction::Insert, "Insert Snippet"),
                (SnippetMenuAction::Copy, "Copy Snippet"),
                (SnippetMenuAction::Edit, "Edit Snippet"),
                (SnippetMenuAction::Duplicate, "Duplicate Snippet"),
            ]);
        }
        items.extend([
            (SnippetMenuAction::New, "New Snippet"),
            (
                SnippetMenuAction::NewFromClipboard,
                "New Snippet from Clipboard",
            ),
        ]);
        if selected {
            items.push((SnippetMenuAction::Delete, "Delete Snippet"));
        }
        items.retain(|(_, label)| {
            label
                .to_lowercase()
                .contains(&self.local.feature_action_query)
        });
        items
    }

    pub(crate) fn script_menu_items(&self) -> Vec<(ScriptMenuAction, &'static str)> {
        if !self.collection_ready(false) {
            return Vec::new();
        }
        let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_ref() else {
            return Vec::new();
        };
        let mut items = Vec::new();
        if mode.is_running() {
            items.push((ScriptMenuAction::Cancel, "Cancel Active Run"));
        } else if mode.selected_row().is_some() {
            items.push((ScriptMenuAction::Run, "Run Script"));
        }
        if let Some(row) = mode.selected_row() {
            items.extend([
                (ScriptMenuAction::Edit, "Edit Script"),
                (ScriptMenuAction::Duplicate, "Duplicate Script"),
            ]);
            if mode.run_state().script_id.as_deref() == Some(&row.id) && !mode.console().is_empty()
            {
                items.push((ScriptMenuAction::ClearConsole, "Clear Output"));
            }
            if !row.running {
                items.push((ScriptMenuAction::Delete, "Delete Script"));
            }
        }
        items.push((ScriptMenuAction::New, "New Script"));
        items.retain(|(_, label)| {
            label
                .to_lowercase()
                .contains(&self.local.feature_action_query)
        });
        items
    }

    pub(crate) fn execute_feature_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        if self.local.window_menu.is_some() {
            self.execute_window_menu(window, cx);
            return;
        }
        match self.local.mode.as_ref().map(FeatureMode::kind) {
            Some(FeatureKind::Snippets) => {
                let Some(selected) = self.local.snippet_menu else {
                    return;
                };
                let Some((action, _)) = self.snippet_menu_items().get(selected).copied() else {
                    return;
                };
                self.local.snippet_menu = None;
                self.focus_feature_search(window, cx);
                self.execute_snippet_menu(action, window, cx);
            }
            Some(FeatureKind::Scripts) => {
                let Some(selected) = self.local.script_menu else {
                    return;
                };
                let Some((action, _)) = self.script_menu_items().get(selected).copied() else {
                    return;
                };
                self.local.script_menu = None;
                self.focus_feature_search(window, cx);
                self.execute_script_menu(action, window, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    pub(crate) fn window_menu_items(&self) -> Vec<(String, crate::window_surface::MenuAction)> {
        let Some(menu) = &self.local.window_menu else {
            return Vec::new();
        };
        menu.items
            .iter()
            .filter(|(title, _)| {
                self.local
                    .feature_action_query
                    .split_whitespace()
                    .all(|word| title.to_lowercase().contains(word))
            })
            .cloned()
            .collect()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn execute_window_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::window_surface::MenuAction;
        use ansa_platform_api::window::management::{COMMANDS, Operation};

        let Some(menu) = &self.local.window_menu else {
            return;
        };
        let Some((_, action)) = self.window_menu_items().get(menu.selected).cloned() else {
            return;
        };
        let (title, items) = match action {
            #[cfg(target_os = "linux")]
            MenuAction::Workspaces => {
                if let Some(target) = menu.target.clone() {
                    self.open_x11_workspace_menu(Some(target), window, cx);
                }
                return;
            }
            #[cfg(target_os = "linux")]
            MenuAction::SwitchWorkspaces => {
                self.open_x11_workspace_menu(None, window, cx);
                return;
            }
            #[cfg(target_os = "linux")]
            MenuAction::SwitchWorkspace(selection) => {
                self.run_x11_workspace_switch(selection, window, cx);
                return;
            }
            MenuAction::Apply(operation) => {
                let target = self.local.window_menu.take().expect("open menu").target;
                self.focus_feature_search(window, cx);
                if let Some(target) = target {
                    self.run_unix_target(target, operation, window, cx);
                }
                return;
            }
            MenuAction::Layouts => {
                let settings = &self.local.unix_window_settings;
                let choices = COMMANDS
                    .iter()
                    .filter_map(|definition| {
                        if !self.local.unix_window_commands.contains(&definition.id) {
                            return None;
                        }
                        let operation @ Operation::Tile(_) = settings.operation(definition.id)?
                        else {
                            return None;
                        };
                        Some((definition.title.into(), MenuAction::Apply(operation)))
                    })
                    .chain(settings.presets.iter().filter_map(|(id, preset)| {
                        Some((
                            preset.name.clone(),
                            MenuAction::Apply(settings.operation(id)?),
                        ))
                    }))
                    .collect::<Vec<_>>();
                ("Apply Window Layout", choices)
            }
            MenuAction::Grid => {
                let grid = crate::window_surface::GridSelection::default();
                if let Some(menu) = &mut self.local.window_menu {
                    menu.grid = Some(grid);
                }
                (
                    "Window Grid",
                    vec![
                        (
                            "Apply Grid".into(),
                            MenuAction::Apply(Operation::Tile(grid.region())),
                        ),
                        ("Save Grid as Custom Command".into(), MenuAction::SaveGrid),
                    ],
                )
            }
            MenuAction::SaveGrid => {
                let Some(grid) = menu.grid else {
                    return;
                };
                let result = self.update_unix_window_settings(cx, |settings| {
                    let id = settings.allocate_id("preset");
                    let name =
                        format!("Custom Window Command {}", id.trim_start_matches("preset-"));
                    settings.presets.insert(
                        id,
                        ansa_alpha::window_settings::CustomCommand {
                            name: name.clone(),
                            edges: grid.region().edges(),
                            pixels: None,
                            input: None,
                            anchor: String::new(),
                            display: None,
                            ignore_gaps: false,
                        },
                    );
                    format!("Saved {name}")
                });
                if result.is_ok() {
                    self.local.window_menu = None;
                    self.focus_feature_search(window, cx);
                }
                self.notify_collection(result.unwrap_or_else(|error| error), cx);
                return;
            }
            MenuAction::WindowSettings => {
                self.local.window_menu = None;
                self.open_unix_window_settings(window, cx);
                return;
            }
            MenuAction::SetPreference(preference) => {
                let result = self.update_unix_window_settings(cx, |settings| {
                    preference.apply(settings);
                    "Window preferences saved".into()
                });
                if result.is_ok() {
                    self.open_unix_window_settings(window, cx);
                }
                self.notify_collection(result.unwrap_or_else(|error| error), cx);
                return;
            }
            MenuAction::Displays => {
                #[cfg(target_os = "macos")]
                let areas = ansa_platform_api::window::management::macos_work_areas();
                #[cfg(target_os = "linux")]
                let areas =
                    ansa_platform_api::window::management::x11_work_areas().unwrap_or_default();
                (
                    "Move to Display",
                    areas
                        .into_iter()
                        .enumerate()
                        .map(|(index, area)| {
                            (
                                format!("Display {} · {}×{}", index + 1, area.width, area.height),
                                MenuAction::Apply(Operation::Display(area)),
                            )
                        })
                        .collect(),
                )
            }
        };
        if let Some(menu) = &mut self.local.window_menu {
            menu.title = title.into();
            menu.items = items;
            menu.selected = 0;
            menu.scroll.scroll_to_item(0);
        }
        self.local.feature_action_query.clear();
        self.action_input
            .update(cx, |input, cx| input.clear(window, cx));
        cx.notify();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn select_unix_grid_cell(
        &mut self,
        cell: [u8; 2],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::window_surface::MenuAction;
        use ansa_platform_api::window::management::Operation;
        if let Some(menu) = &mut self.local.window_menu
            && let Some(grid) = &mut menu.grid
            && let Some((_, apply)) = menu.items.first_mut()
        {
            grid.select(cell);
            *apply = MenuAction::Apply(Operation::Tile(grid.region()));
            cx.notify();
        }
    }

    #[cfg(windows)]
    fn execute_window_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::window_surface::MenuAction;
        let Some(menu) = &self.local.window_menu else {
            return;
        };
        let Some((_, action)) = self.window_menu_items().get(menu.selected).cloned() else {
            return;
        };
        let (title, items) = match action {
            MenuAction::Geometry(resize) => {
                if let Some(target) = self.local.window_menu.take().and_then(|menu| menu.target) {
                    self.open_exact_window_editor(Some(target), resize, window, cx);
                }
                return;
            }
            MenuAction::Apply(operation) => {
                let target = self.local.window_menu.take().and_then(|menu| menu.target);
                self.focus_feature_search(window, cx);
                self.run_window_operation(target, operation, window, cx);
                return;
            }
            MenuAction::Configure
            | MenuAction::Favorite
            | MenuAction::Settings
            | MenuAction::Duplicate
            | MenuAction::RunCommand => {
                let Some(id) = self.local.window_menu.take().and_then(|menu| menu.command) else {
                    return;
                };
                self.focus_feature_search(window, cx);
                match action {
                    MenuAction::Configure => self.configure_window_command(id, window, cx),
                    MenuAction::Favorite => self.toggle_window_favorite(&id, cx),
                    MenuAction::Settings => self.open_window_editor(
                        crate::window_editor::EditorKind::Settings,
                        window,
                        cx,
                    ),
                    MenuAction::Duplicate => self.duplicate_window_command(&id, window, cx),
                    MenuAction::RunCommand => self.execute_window_command(&id, window, cx),
                    _ => unreachable!(),
                }
                cx.notify();
                return;
            }
            MenuAction::Layouts => (
                "Apply Window Layout",
                window_management::COMMANDS
                    .iter()
                    .filter(|definition| {
                        matches!(
                            definition.operation,
                            Operation::Tile(_) | Operation::Maximize
                        )
                    })
                    .filter_map(|definition| {
                        Some((
                            definition.title.to_owned(),
                            MenuAction::Apply(
                                self.local.window_config.settings.operation(definition.id)?,
                            ),
                        ))
                    })
                    .chain(self.local.window_config.settings.presets.iter().filter_map(
                        |(id, preset)| {
                            Some((
                                preset.name.clone(),
                                MenuAction::Apply(self.local.window_config.settings.operation(id)?),
                            ))
                        },
                    ))
                    .collect(),
            ),
            MenuAction::Displays => {
                let Some(items) = self.window_display_items(cx) else {
                    return;
                };
                ("Move to Display", items)
            }
        };
        if let Some(menu) = self.local.window_menu.as_mut() {
            menu.title = title.into();
            menu.items = items;
            menu.selected = 0;
            menu.scroll.scroll_to_item(0);
        }
        self.local.feature_action_query.clear();
        self.action_input
            .update(cx, |input, cx| input.clear(window, cx));
        cx.notify();
    }

    #[cfg(windows)]
    fn window_display_items(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Vec<(String, crate::window_surface::MenuAction)>> {
        let displays = match window_management::displays() {
            Ok(displays) if displays.len() > 1 => displays,
            Ok(_) => {
                self.notify_collection("No other display is connected.".into(), cx);
                return None;
            }
            Err(error) => {
                self.notify_collection(error.to_string(), cx);
                return None;
            }
        };
        Some(
            displays
                .into_iter()
                .enumerate()
                .map(|(index, display)| {
                    (
                        format!(
                            "Display {} · {} · {} × {}{}",
                            index + 1,
                            display.name.trim_start_matches(r"\\.\"),
                            display.resolution.0,
                            display.resolution.1,
                            if display.primary { " · Primary" } else { "" }
                        ),
                        crate::window_surface::MenuAction::Apply(Operation::Display(display.work)),
                    )
                })
                .collect(),
        )
    }

    #[cfg(windows)]
    pub(crate) fn open_display_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.previous_target.clone() else {
            self.notify_collection("No eligible target window.".into(), cx);
            return;
        };
        let Some(items) = self.window_display_items(cx) else {
            return;
        };
        self.set_window_query("window management ", window, cx);
        let mut menu =
            crate::window_surface::WindowMenu::new(Some(target), "Move to Display".into());
        menu.items = items;
        self.local.window_menu = Some(menu);
        self.local.feature_action_query.clear();
        self.action_input
            .update(cx, |input, cx| input.clear(window, cx));
        compat::focus(window, &self.action_input.focus_handle(cx), cx);
        cx.notify();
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
                if let Some(row) = row {
                    self.insert_snippet_and_close(&row.id, window, cx);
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
                    self.notify_collection(self.status.clone(), cx);
                } else if text.len() > ansa_snippets::MAX_BODY_BYTES {
                    self.status = "Clipboard text is too large for a snippet".to_owned();
                    self.notify_collection(self.status.clone(), cx);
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
                        form.values = vec![name, String::new(), String::new(), text];
                    }
                    self.populate_form_inputs(window, cx);
                    self.status = "Snippet editor".to_owned();
                    self.sync_mode_status();
                }
            }
            SnippetMenuAction::Delete => {
                if let Some(row) = row {
                    self.confirm_collection_delete(
                        FeatureKind::Snippets,
                        row.id,
                        &row.name,
                        window,
                        cx,
                    );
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
                if let Some(row) = row {
                    self.run_script(&row.id, cx);
                }
            }
            ScriptMenuAction::Cancel => {
                if let Some(FeatureMode::Scripts(mode)) = self.local.mode.as_mut()
                    && let Some(ScriptIntent::Cancel { run }) =
                        mode.apply_action(ScriptAction::Cancel)
                {
                    self.cancel_script(run, cx);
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
                    self.confirm_collection_delete(
                        FeatureKind::Scripts,
                        row.id,
                        &row.name,
                        window,
                        cx,
                    );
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
        if !self.collection_ready(true) {
            return;
        }
        let (kind, values, tags) = match row {
            None => (
                FormKind::Snippet {
                    id: None,
                    duplicate: false,
                },
                vec![String::new(), String::new(), String::new(), String::new()],
                Vec::new(),
            ),
            Some(row) => {
                let name = if duplicate {
                    duplicate_name(&row.name, ansa_snippets::MAX_NAME_CHARS)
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
                        if duplicate {
                            String::new()
                        } else {
                            row.keyword.unwrap_or_default()
                        },
                        String::new(),
                        row.body,
                    ],
                    row.tags,
                )
            }
        };
        self.local.snippet_menu = None;
        self.local.script_menu = None;
        self.local.form_generation = self.local.form_generation.wrapping_add(1);
        self.local.form = Some(FeatureForm::new(kind, values, tags, 3));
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
        if !self.collection_ready(false) {
            return;
        }
        let existing = row.as_ref().and_then(|row| {
            ScriptId::new(row.id.clone())
                .ok()
                .and_then(|id| self.local.scripts.as_ref()?.library().get(&id).cloned())
        });
        let (kind, values) = match (row, existing) {
            (Some(row), Some(script)) => {
                let name = if duplicate {
                    duplicate_name(&script.name, ansa_scripts::MAX_NAME_CHARS)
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
                        script.description,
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
                        duplicate_name(&row.name, ansa_scripts::MAX_NAME_CHARS)
                    } else {
                        row.name.clone()
                    },
                    row.keyword.clone().unwrap_or_default(),
                    row.program.clone(),
                    quote_arguments(&row.args),
                    row.cwd.unwrap_or_default(),
                    row.description,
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
        self.local.form_generation = self.local.form_generation.wrapping_add(1);
        self.local.form = Some(FeatureForm::new(kind, values, Vec::new(), 2));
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
        self.editor_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
        for (index, input) in self.form_inputs.iter().take(form.field_count()).enumerate() {
            let lines = form.visible_lines(index);
            let fill = form.is_snippet() && index == 3;
            let value = values.get(index).cloned().unwrap_or_default();
            let placeholder = placeholders
                .get(index)
                .copied()
                .unwrap_or("Field")
                .to_owned();
            input.update(cx, |input, cx| {
                input.set_visible_lines(lines, cx);
                input.set_fill_height(fill, cx);
                #[cfg(feature = "upstream-candidate")]
                if let Some(label) = form.field_labels().get(index) {
                    input.set_accessibility_label(*label, cx);
                }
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
        #[cfg(windows)]
        if self.window_field_changed(index, value) {
            cx.notify();
            return;
        }
        if let Some(form) = self.local.form.as_mut()
            && let Some(slot) = form.values.get_mut(index)
            && slot != value
        {
            *slot = value.to_owned();
            if form.error_field.is_none_or(|field| field == index) {
                form.error = None;
                form.error_field = None;
            }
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
        let order = form.tab_order();
        let current = order
            .iter()
            .position(|&index| self.form_inputs[index].focus_handle(cx).is_focused(window))
            .or_else(|| order.iter().position(|&index| index == form.focus))
            .unwrap_or_default();
        form.focus = order[if forward {
            (current + 1) % order.len()
        } else {
            (current + order.len() - 1) % order.len()
        }];
        let focus = form.focus;
        if window.viewport_size().width < gpui::px(crate::collection_editor::TWO_COLUMNS_WIDTH) {
            self.editor_scroll.scroll_to_item(
                order
                    .iter()
                    .position(|&index| index == focus)
                    .unwrap_or_default(),
            );
        }
        if let Some(input) = self.form_inputs.get(focus) {
            compat::focus(window, &input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_placeholder_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) {
            return;
        }
        if let Some(form) = self
            .local
            .form
            .as_mut()
            .filter(|form| form.is_snippet() && !form.confirming_discard)
        {
            form.placeholder = form.placeholder.is_none().then_some(0);
            let focus = if form.placeholder.is_some() {
                self.actions_focus.clone()
            } else {
                self.form_inputs[3].focus_handle(cx)
            };
            compat::focus(window, &focus, cx);
            cx.notify();
        }
    }

    pub(crate) fn move_placeholder(&mut self, delta: i32, cx: &mut Context<Self>) -> bool {
        let Some(index) = self
            .local
            .form
            .as_mut()
            .and_then(|form| form.placeholder.as_mut())
        else {
            return false;
        };
        *index = index
            .saturating_add_signed(delta as isize)
            .min(ansa_snippets::PLACEHOLDER_NAMES.len() - 1);
        cx.notify();
        true
    }

    pub(crate) fn insert_placeholder(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(name) = ansa_snippets::PLACEHOLDER_NAMES.get(index)
            && let Some(form) = self.local.form.as_mut()
            && form.placeholder.take().is_some()
        {
            use gpui::EntityInputHandler;
            let input = &self.form_inputs[3];
            compat::focus(window, &input.focus_handle(cx), cx);
            input.update(cx, |input, cx| {
                input.replace_text_in_range(None, &format!("{{{name}}}"), window, cx);
            });
            cx.notify();
        }
    }

    pub(crate) fn add_editor_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.local.form.as_mut().filter(|form| form.is_snippet()) else {
            return;
        };
        let mut tags = form.tags.clone();
        tags.extend(pending_tags(&form.values[2]));
        let tags = distinct_tags(tags);
        if tags.len() > ansa_snippets::MAX_TAGS
            || tags
                .iter()
                .any(|tag| tag.chars().count() > ansa_snippets::MAX_TAG_CHARS)
        {
            form.error = Some(format!(
                "Up to {} tags, {} characters each.",
                ansa_snippets::MAX_TAGS,
                ansa_snippets::MAX_TAG_CHARS
            ));
            form.error_field = Some(2);
        } else {
            form.tags = tags;
            form.values[2].clear();
            form.error = None;
            form.error_field = None;
            self.form_inputs[2].update(cx, |input, cx| input.clear(window, cx));
        }
        compat::focus(window, &self.form_inputs[2].focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn remove_editor_tag(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.local.form.as_mut().filter(|form| form.is_snippet())
            && let Some(index) = index.or_else(|| form.tags.len().checked_sub(1))
            && index < form.tags.len()
        {
            form.tags.remove(index);
            if form.error_field == Some(2) {
                form.error = None;
                form.error_field = None;
            }
            compat::focus(window, &self.form_inputs[2].focus_handle(cx), cx);
            cx.notify();
        }
    }

    pub(crate) fn pick_script_path(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) || !matches!(index, 2 | 4) {
            return;
        }
        let Some(form) =
            self.local.form.as_mut().filter(|form| {
                !form.is_snippet() && !form.choosing_path && !form.confirming_discard
            })
        else {
            return;
        };
        form.choosing_path = true;
        let input = &self.form_inputs[index];
        compat::focus(window, &input.focus_handle(cx), cx);
        let generation = self.local.form_generation;
        let files = index == 2;
        let answer = cx.prompt_for_paths(gpui::PathPromptOptions {
            files,
            directories: !files,
            multiple: false,
            prompt: Some(if files {
                "Choose Program".into()
            } else {
                "Choose Working Directory".into()
            }),
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let path = match answer.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                _ => Err("Could not open the system picker. Enter the path manually."),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                if this.local.form_generation != generation {
                    return;
                }
                let Some(form) = this.local.form.as_mut() else {
                    return;
                };
                form.choosing_path = false;
                let input = &this.form_inputs[index];
                match path {
                    Ok(Some(path))
                        if path.to_str().is_some_and(|path| {
                            !path.contains(['\n', '\r']) && path.chars().count() <= 4096
                        }) =>
                    {
                        input.update(cx, |input, cx| {
                            input.set_value(path.to_str().unwrap_or_default(), window, cx)
                        });
                    }
                    Ok(Some(_)) => {
                        form.error = Some("This path cannot be represented in this field.".into());
                        form.error_field = Some(index);
                    }
                    Err(error) => {
                        form.error = Some(error.into());
                        form.error_field = Some(index);
                    }
                    Ok(None) => {}
                }
                compat::focus(window, &input.focus_handle(cx), cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves the open form. On validation failure the form stays open.
    pub(crate) fn save_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_composing(cx) {
            return;
        }
        let Some(form) = self.local.form.clone() else {
            return;
        };
        if form.choosing_path || form.confirming_discard {
            return;
        }
        if let Some((field, message)) = form.validation() {
            self.show_form_error(Some(field), message, window, cx);
            return;
        }
        let result = match &form.kind {
            FormKind::Snippet { id, .. } => self.save_snippet_form(&form, id.as_deref(), cx),
            FormKind::Script { id, .. } => self.save_script_form(&form, id.as_deref()),
        };
        match result {
            Ok(saved_id) => {
                self.local.form = None;
                for input in &self.form_inputs {
                    input.update(cx, |input, cx| input.clear(window, cx));
                }
                self.focus_feature_search(window, cx);
                self.refresh_snippet_mode();
                self.refresh_script_mode();
                self.rebuild_feature_providers();
                if !self.select_saved_collection_row(&saved_id) {
                    self.collection_input
                        .update(cx, |input, cx| input.clear(window, cx));
                    self.filter_collection("");
                    self.select_saved_collection_row(&saved_id);
                }
                self.status = match form.kind {
                    FormKind::Snippet { id: Some(_), .. } => "Snippet updated".to_owned(),
                    FormKind::Snippet { id: None, .. } => "Snippet created".to_owned(),
                    FormKind::Script { id: Some(_), .. } => "Script updated".to_owned(),
                    FormKind::Script { id: None, .. } => "Script created".to_owned(),
                };
                self.sync_mode_status();
                self.notify_collection(self.status.clone(), cx);
            }
            Err(error) => {
                let field = error.to_lowercase().contains("keyword").then_some(1);
                self.show_form_error(field, error, window, cx);
            }
        }
        cx.notify();
    }

    fn show_form_error(
        &mut self,
        field: Option<usize>,
        error: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(form) = self.local.form.as_mut() {
            form.error = Some(error);
            form.error_field = field;
            if let Some(index) = field {
                form.focus = index;
                compat::focus(window, &self.form_inputs[index].focus_handle(cx), cx);
                if window.viewport_size().width
                    < gpui::px(crate::collection_editor::TWO_COLUMNS_WIDTH)
                    && let Some(position) =
                        form.tab_order().iter().position(|&field| field == index)
                {
                    self.editor_scroll.scroll_to_item(position);
                }
            }
            cx.notify();
        }
    }

    fn select_saved_collection_row(&mut self, id: &str) -> bool {
        let index = match self.local.mode.as_ref() {
            Some(FeatureMode::Snippets(mode)) => mode.rows().iter().position(|row| row.id == id),
            Some(FeatureMode::Scripts(mode)) => mode.visible_rows().position(|row| row.id == id),
            _ => None,
        };
        if let (Some(mode), Some(index)) = (self.local.mode.as_mut(), index) {
            mode.select_index(index);
            self.reveal_collection_selection();
        }
        index.is_some()
    }

    fn save_snippet_form(
        &mut self,
        form: &FeatureForm,
        id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let name = form.values.first().map_or("", String::as_str).trim();
        let body = form.values[3].clone();
        if name.is_empty() || body.trim().is_empty() {
            return Err("A snippet name and body are required".to_owned());
        }
        let keyword = form
            .values
            .get(1)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let tags = form.effective_tags();
        let draft = crate::views::snippets::SnippetDraft {
            name: name.to_owned(),
            keyword: keyword.unwrap_or_default(),
            body,
            tags: String::new(),
        };
        match id {
            Some(id) => self.update_snippet(id, &draft, tags, cx),
            None => self.create_snippet_from_draft(&draft, tags, cx),
        }
    }

    fn save_script_form(&mut self, form: &FeatureForm, id: Option<&str>) -> Result<String, String> {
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
        let args = split_arguments(&form.values[3])?;
        let cwd = form
            .values
            .get(4)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from);
        let description = form.values[5].clone();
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
                    .map(|_| id.to_owned())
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
                .map(|script| script.id.as_str().to_owned())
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
        #[cfg(target_os = "linux")]
        if self.native_host.lifecycle.backend == ansa_platform_api::host_lifecycle::HostBackend::X11
        {
            self.dismiss(true, window, cx);
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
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
                #[cfg(not(windows))]
                {
                    self.local.clipboard_capture_generation =
                        self.local.clipboard_capture_generation.wrapping_add(1);
                }
                if let Some(service) = self.local.clipboard.as_mut() {
                    let _ = service.clear();
                }
                self.refresh_clipboard_rows("", cx);
                self.rebuild_feature_providers();
                cx.notify();
            }
            ClipboardMenuAction::Pause => {
                #[cfg(not(windows))]
                {
                    self.local.clipboard_capture_generation =
                        self.local.clipboard_capture_generation.wrapping_add(1);
                }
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
                #[cfg(not(windows))]
                {
                    self.local.clipboard_capture_generation =
                        self.local.clipboard_capture_generation.wrapping_add(1);
                }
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
    pub(crate) fn feature_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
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
                    self.clipboard_action(id, false, window, cx);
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
                if crate::result_presentation::command(command)
                    .primary
                    .is_none()
                {
                    self.notify_collection(
                        "Copying this clipboard format is unavailable on this platform.".into(),
                        cx,
                    );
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
                self.insert_snippet_and_close(command.id.local(), window, cx);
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
                #[cfg(windows)]
                {
                    if command.id.as_str() == ansa_alpha::WINDOW_CATALOG_COMMAND_ID {
                        self.set_window_query("window management ", window, cx);
                        return;
                    }
                    self.execute_window_command(command.id.local(), window, cx);
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if command.id.as_str() == ansa_alpha::WINDOW_CATALOG_COMMAND_ID {
                    self.set_window_query("window management ", window, cx);
                    return;
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if command.search_role == ansa_domain::SearchRole::WindowManagement {
                    self.execute_unix_window_command(command.id.local(), window, cx);
                    return;
                }
                #[cfg(not(windows))]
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn execute_unix_window_command(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ansa_alpha::window_settings::{apply_unix_layout, capture_unix_layout};

        #[cfg(target_os = "linux")]
        if self.local.unix_window_commands.contains(&id) {
            use ansa_platform_api::window::management::X11WorkspaceSelection;
            match id {
                "switch-workspace" => {
                    self.open_x11_workspace_menu(None, window, cx);
                    return;
                }
                "move-to-workspace" => {
                    if let Some(target) = self.local.x11_placement_target.clone() {
                        self.open_x11_workspace_menu(Some(target), window, cx);
                    } else {
                        self.notify_collection(
                            "Focus a window and summon ANSA before moving it to a workspace."
                                .into(),
                            cx,
                        );
                    }
                    return;
                }
                "switch-next-workspace" | "switch-previous-workspace" => {
                    let step = if id == "switch-next-workspace" { 1 } else { -1 };
                    self.run_x11_workspace_switch(X11WorkspaceSelection::Step(step), window, cx);
                    return;
                }
                _ => {}
            }
        }
        if let Some(operation) = self.unix_operation(id) {
            self.run_unix_placement(operation, window, cx);
            return;
        }
        if !self.local.unix_window_commands.contains(&"left-half") {
            self.notify_collection(
                "This window command is not available in this session.".into(),
                cx,
            );
            return;
        }
        if id == "settings" {
            self.open_unix_window_settings(window, cx);
        } else if id == "capture-layout" {
            if self.driver.is_none() {
                self.notify_collection("Window settings storage is not available.".into(), cx);
                return;
            }
            #[cfg(target_os = "macos")]
            self.save_unix_layout(capture_unix_layout(), cx);
            #[cfg(target_os = "linux")]
            {
                let task = cx
                    .background_executor()
                    .spawn(async { capture_unix_layout() });
                cx.spawn(async move |this, cx| {
                    let captured = task.await;
                    let _ = this.update(cx, |this, cx| this.save_unix_layout(captured, cx));
                })
                .detach();
            }
        } else if let Some(layout) = self.local.unix_window_settings.layouts.get(id).cloned()
            && !self
                .local
                .unix_window_settings
                .commands
                .get(id)
                .is_some_and(|prefs| prefs.disabled)
        {
            let message = |result: Result<(), String>| {
                result
                    .err()
                    .unwrap_or_else(|| "Saved window layout applied".into())
            };
            #[cfg(target_os = "macos")]
            self.notify_collection(message(apply_unix_layout(&layout)), cx);
            #[cfg(target_os = "linux")]
            {
                if let Err(error) = self.dismiss_x11(true, window, cx) {
                    self.notify_collection(format!("Could not dismiss ANSA: {error}"), cx);
                    return;
                }
                let task = cx
                    .background_executor()
                    .spawn(async move { apply_unix_layout(&layout) });
                cx.spawn(async move |this, cx| {
                    let result = task.await;
                    let _ = this.update(cx, |this, cx| this.notify_collection(message(result), cx));
                })
                .detach();
            }
        } else {
            self.notify_collection("This saved window layout is not available.".into(), cx);
        }
    }

    #[cfg(target_os = "linux")]
    fn open_x11_workspace_menu(
        &mut self,
        target: Option<UnixWindowTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::window_surface::{MenuAction, WindowMenu};
        use ansa_platform_api::window::management::{
            Operation, X11WorkspaceSelection, x11_workspaces,
        };
        let workspaces = match x11_workspaces() {
            Ok(workspaces) => workspaces,
            Err(error) => {
                self.notify_collection(error.to_string(), cx);
                return;
            }
        };
        let moving = target.is_some();
        self.local.window_menu = Some(WindowMenu {
            target,
            grid: None,
            title: if moving {
                "Move Window to Workspace"
            } else {
                "Switch to Workspace"
            }
            .into(),
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            items: workspaces
                .names
                .into_iter()
                .enumerate()
                .map(|(index, name)| {
                    let index = index as u32;
                    let current = if index == workspaces.current {
                        " · Current"
                    } else {
                        ""
                    };
                    let action = if moving {
                        MenuAction::Apply(Operation::Workspace(index))
                    } else {
                        MenuAction::SwitchWorkspace(X11WorkspaceSelection::Index(index))
                    };
                    (format!("{} · {name}{current}", index + 1), action)
                })
                .collect(),
        });
        self.local.feature_action_query.clear();
        self.action_input
            .update(cx, |input, cx| input.clear(window, cx));
        compat::focus(window, &self.action_input.focus_handle(cx), cx);
        cx.notify();
    }

    #[cfg(target_os = "linux")]
    fn run_x11_workspace_switch(
        &mut self,
        selection: ansa_platform_api::window::management::X11WorkspaceSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.dismiss_x11(false, window, cx) {
            self.notify_collection(format!("Could not dismiss ANSA: {error}"), cx);
            return;
        }
        self.local.window_menu = None;
        let task = cx.background_executor().spawn(async move {
            ansa_platform_api::window::management::switch_x11_workspace(selection)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.notify_collection(window_outcome_message(result), cx);
            });
        })
        .detach();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn open_unix_window_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.local.window_menu = Some(crate::window_surface::WindowMenu::unix_settings(
            &self.local.unix_window_settings,
        ));
        self.local.feature_action_query.clear();
        self.action_input
            .update(cx, |input, cx| input.clear(window, cx));
        compat::focus(window, &self.action_input.focus_handle(cx), cx);
        cx.notify();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn save_unix_layout(
        &mut self,
        captured: Result<Vec<ansa_alpha::window_settings::LayoutWindow>, String>,
        cx: &mut Context<Self>,
    ) {
        use ansa_alpha::window_settings::SavedLayout;
        let result = captured.and_then(|windows| {
            if windows.is_empty() {
                return Err("No eligible open windows to save.".into());
            }
            self.update_unix_window_settings(cx, |settings| {
                let id = settings.allocate_id("layout");
                let name = format!("Saved Window Layout {}", id.trim_start_matches("layout-"));
                settings.layouts.insert(
                    id,
                    SavedLayout {
                        name: name.clone(),
                        windows,
                    },
                );
                format!("Saved {name}")
            })
        });
        self.notify_collection(result.unwrap_or_else(|error| error), cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn update_unix_window_settings(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut ansa_alpha::window_settings::WindowSettings) -> String,
    ) -> Result<String, String> {
        use ansa_alpha::window_settings::WindowSettings;
        let driver = self
            .driver
            .as_ref()
            .ok_or("Window settings storage is not available.")?;
        let (mut settings, revision) = WindowSettings::load(driver)?;
        let message = update(&mut settings);
        settings.save(driver, revision)?;
        self.local.unix_window_settings = settings;
        self.rebuild_unix_window_provider();
        self.register_unix_window_shortcuts(cx);
        self.resync_search();
        Ok(message)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn run_unix_placement(
        &mut self,
        operation: ansa_platform_api::window::management::Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(target_os = "linux")]
        let target = self.local.x11_placement_target.clone();
        #[cfg(target_os = "macos")]
        let target = self.local.macos_placement_target;
        let Some(target) = target else {
            self.notify_collection(
                "Focus an application and use the global ANSA shortcut to capture a target.".into(),
                cx,
            );
            return;
        };
        self.run_unix_target(target, operation, window, cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn run_unix_target(
        &mut self,
        target: UnixWindowTarget,
        operation: ansa_platform_api::window::management::Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preferences = self.local.unix_window_settings.placement_preferences();
        #[cfg(target_os = "macos")]
        {
            let result = ansa_platform_api::window::management::apply_macos_placement(
                target,
                operation,
                preferences,
            );
            if matches!(
                result,
                Ok(ansa_platform_api::window::WindowOutcome::Applied)
            ) {
                self.dismiss(false, window, cx);
            }
            self.notify_collection(window_outcome_message(result), cx);
        }
        #[cfg(target_os = "linux")]
        {
            use ansa_platform_api::window::management::Operation;
            let restore = !matches!(
                operation,
                Operation::Minimize
                    | Operation::Close
                    | Operation::Focus
                    | Operation::Workspace(_)
                    | Operation::WorkspaceStep(_)
            );
            if let Err(error) = self.dismiss_x11(restore, window, cx) {
                self.notify_collection(format!("Could not dismiss ANSA: {error}"), cx);
                return;
            }
            let task = cx.background_executor().spawn(async move {
                ansa_platform_api::window::management::apply_x11_with_preferences(
                    &target,
                    operation,
                    preferences,
                )
            });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |this, cx| {
                    this.notify_collection(window_outcome_message(result), cx);
                });
            })
            .detach();
        }
    }

    /// Copies the target of a provider command without inserting it.
    pub(crate) fn copy_feature_command(
        &mut self,
        command: &Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match command.search_role {
            ansa_domain::SearchRole::ClipboardText
            | ansa_domain::SearchRole::ClipboardImage
            | ansa_domain::SearchRole::ClipboardFiles => match command.id.local().parse::<u64>() {
                Ok(id) => {
                    self.clipboard_action(id, false, window, cx);
                    true
                }
                Err(_) => false,
            },
            ansa_domain::SearchRole::Snippet => {
                self.copy_snippet(command.id.local(), cx);
                true
            }
            ansa_domain::SearchRole::OpenWindow => {
                cx.write_to_clipboard(ClipboardItem::new_string(command.title.clone()));
                self.status = format!("Copied window title: {}", command.title);
                self.notify_collection(self.status.clone(), cx);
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
        self.clipboard_action(id, true, window, cx);
    }

    fn close_after_clipboard_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.finish_quick_action(window, cx);
    }

    fn clipboard_action(
        &mut self,
        id: u64,
        close: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.local.clipboard_replay_running {
            return;
        }
        let Some(service) = self.local.clipboard.as_mut() else {
            return;
        };
        let item = match service.store_mut().decrypt_item(id) {
            Ok(item) => item,
            Err(error) => {
                self.finish_clipboard_copy(id, Err(error.to_string()), cx);
                return;
            }
        };
        #[cfg(windows)]
        let owner = match clipboard_owner_window(window) {
            Ok(owner) => owner,
            Err(error) => {
                self.finish_clipboard_copy(id, Err(error), cx);
                return;
            }
        };
        self.local.clipboard_replay_running = true;
        let token = self.engine.query_token();
        let task = cx.background_executor().spawn(async move {
            #[cfg(windows)]
            return copy_history_content(owner, &item.content);
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            return ansa_clipboard::write_clipboard_content(&item.content)
                .map_err(|error| error.to_string());
            #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
            Err("native clipboard replay is unavailable on this platform".to_owned())
        });
        cx.spawn_in(window, async move |this, cx| {
            let copied = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.local.clipboard_replay_running = false;
                let same_view = token == this.engine.query_token() && this.visible;
                if this.finish_clipboard_copy(id, copied, cx) && close && same_view {
                    this.close_after_clipboard_copy(window, cx);
                }
            });
        })
        .detach();
    }

    fn finish_clipboard_copy(
        &mut self,
        id: u64,
        copied: Result<(), String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut close = false;
        self.status = match copied {
            Ok(()) => match self
                .local
                .clipboard
                .as_mut()
                .map(|service| service.store_mut().record_copy(id, unix_now()))
            {
                Some(Ok(_)) => {
                    close = true;
                    let query = self.feature_query();
                    self.refresh_clipboard_rows(&query, cx);
                    self.rebuild_feature_providers();
                    if let Ok(command_id) = CommandId::from_parts("clipboard", id.to_string()) {
                        self.engine.record_use(&command_id);
                    }
                    "Clipboard item copied — paste manually".to_owned()
                }
                Some(Err(error)) => format!("Copied, but history could not be updated: {error}"),
                None => "Clipboard item copied — paste manually".to_owned(),
            },
            Err(error) => format!("Clipboard copy failed: {error}"),
        };
        if let Some(FeatureMode::Clipboard(mode)) = self.local.mode.as_mut() {
            mode.set_status(ClipboardStatus::Message(self.status.clone()));
        }
        self.notify_collection(self.status.clone(), cx);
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
            self.delete_snippet(name.trim(), window, cx);
            return;
        }
        let intent = match self.local.mode.as_mut() {
            Some(FeatureMode::Snippets(mode))
                if mode.all_rows().is_empty() && trimmed.is_empty() =>
            {
                self.open_snippet_form(None, false, window, cx);
                return;
            }
            Some(FeatureMode::Snippets(mode)) => mode.activate(),
            _ => None,
        };
        match intent {
            Some(SnippetIntent::Insert { id }) => {
                self.insert_snippet_and_close(&id, window, cx);
            }
            Some(SnippetIntent::Copy { id }) => {
                if self.copy_snippet(&id, cx) {
                    self.finish_quick_action(window, cx);
                }
            }
            Some(SnippetIntent::Delete { id }) => self.delete_snippet_id(&id, cx),
            Some(SnippetIntent::Create(draft)) => {
                let _ = self.create_snippet_from_draft(&draft, draft.tag_list(), cx);
            }
            Some(SnippetIntent::Update { id, draft }) => {
                let _ = self.update_snippet(&id, &draft, draft.tag_list(), cx);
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
            self.delete_script(name.trim(), window, cx);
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
            Some(FeatureMode::Scripts(mode))
                if mode.rows().is_empty() && !mode.is_running() && trimmed.is_empty() =>
            {
                self.open_script_form(None, false, window, cx);
                return;
            }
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

    fn activate_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if let Some(FeatureMode::Windows(mode)) = &self.local.mode
            && let Some(id) = mode.selected().and_then(|row| row.command_id.clone())
        {
            if let Ok(id) = CommandId::from_parts("window", &id) {
                self.engine.record_use(&id);
            }
            self.execute_window_command(&id, window, cx);
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(FeatureMode::Windows(mode)) = &self.local.mode
            && mode.catalog
        {
            if let Some(id) = mode.selected().and_then(|row| row.command_id.clone()) {
                self.execute_unix_window_command(&id, window, cx);
            }
            return;
        }
        let query = self.feature_query();
        let (_filter, action) = query.split_once('|').unwrap_or((&query, ""));
        let action_text = action.trim();
        let Some(action) = parse_window_action(action_text) else {
            self.notify_collection(format!("Unknown window action: {action_text}"), cx);
            return;
        };
        #[cfg(windows)]
        {
            let Some(FeatureMode::Windows(mode)) = &self.local.mode else {
                return;
            };
            let Some(row) = mode.selected() else {
                return;
            };
            let target = mode.targets.get(&row.id).cloned();
            let operation = legacy_window_operation(action);
            self.run_window_operation(target, operation, window, cx);
        }
        #[cfg(not(windows))]
        {
            let _ = window;
            if let Some(FeatureMode::Windows(mode)) = self.local.mode.as_mut() {
                mode.apply_query(_filter.trim());
                let outcome = mode.activate(action);
                self.status = mode.status().to_owned();
                if outcome.is_some() {
                    // Ids and geometry are snapshot-scoped; refresh after acting.
                    mode.refresh();
                    mode.use_catalog_artwork(&self.native_entries);
                    mode.apply_query(_filter.trim());
                }
            }
            if self.local.mode.is_some() {
                self.refresh_windows();
                self.rebuild_feature_providers();
            }
            cx.notify();
        }
    }

    pub(crate) fn window_action_label(&self) -> Option<&'static str> {
        #[cfg(windows)]
        if let Some(editor) = &self.local.window_config.editor {
            return Some(editor.primary());
        }
        let Some(FeatureMode::Windows(mode)) = self.local.mode.as_ref() else {
            return None;
        };
        let row = mode.selected()?;
        if let Some(operation) = row.operation {
            return Some(operation.primary());
        }
        if let Some(id) = &row.command_id {
            return Some(match id.as_str() {
                "move-exact" => "Move Window",
                "resize-exact" => "Resize Window",
                "capture-layout" => "Capture Layout",
                _ if id.starts_with("layout-") => "Apply Layout",
                _ => "Open",
            });
        }
        let query = self.feature_query();
        let action = parse_window_action(
            query
                .split_once('|')
                .map_or("", |(_, action)| action.trim()),
        )?;
        Some(match action {
            WindowAction::Focus => "Focus Window",
            _ => action.label(),
        })
    }

    fn reset_root_to_feature(
        &mut self,
        kind: FeatureKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_window_query(&format!("{} ", kind.prefix()), window, cx);
    }

    pub(crate) fn set_window_query(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use gpui::EntityInputHandler;
        self.input.update(cx, |input, cx| {
            let length = input.text().encode_utf16().count();
            input.replace_text_in_range(Some(0..length), text, window, cx);
        });
        cx.notify();
    }

    #[cfg(windows)]
    pub(crate) fn run_window_operation(
        &mut self,
        target: Option<window_management::Target>,
        operation: Operation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = target else {
            self.notify_collection(
                "No eligible target window. Focus an application and summon ANSA again.".into(),
                cx,
            );
            return;
        };
        if self.smoke_fixture {
            return;
        }
        if let Operation::FocusStep { step, same_app } = operation {
            let token = self.engine.query_token();
            let task = cx.background_executor().spawn(async move {
                window_management::navigation_target(&target, step, same_app)
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.visible
                        && token == this.engine.query_token()
                        && this
                            .native_handle
                            .is_some_and(ansa_platform_windows::launcher_is_foreground)
                    {
                        match result {
                            Ok(next) => {
                                this.run_window_operation(Some(next), Operation::Focus, window, cx)
                            }
                            Err(error) => this.notify_collection(error.to_string(), cx),
                        }
                    }
                });
            })
            .detach();
            return;
        }
        let ready = if operation == Operation::Focus {
            // The launcher may lose permission to activate another window as
            // soon as it hides. Issue the request while it still has focus.
            window_management::request_focus(&target)
        } else {
            window_management::validate(&target)
        };
        if let Err(error) = ready {
            let message = match error {
                ansa_platform_api::window::WindowError::NotFound { .. } => {
                    "The target window is no longer available.".into()
                }
                _ => error.to_string(),
            };
            self.notify_collection(message, cx);
            return;
        }
        let restore = !matches!(
            operation,
            Operation::Minimize
                | Operation::MinimizeDisplay
                | Operation::Close
                | Operation::Focus
                | Operation::FocusStep { .. }
        );
        self.dismiss(restore, window, cx);
        if self.visible {
            self.notify_collection(
                "Could not dismiss the launcher to apply the window command.".into(),
                cx,
            );
            return;
        }
        let preferences = self.local.window_config.preferences();
        let task = cx
            .background_executor()
            .spawn(async move { window_management::apply(&target, operation, preferences) });
        cx.spawn(async move |this, cx| {
            let message = match task.await {
                Ok(ansa_platform_api::window::WindowOutcome::Applied) => return,
                Ok(outcome) => outcome.to_string(),
                Err(ansa_platform_api::window::WindowError::NotFound { .. }) => {
                    "The target window is no longer available.".into()
                }
                Err(error) => error.to_string(),
            };
            let _ = this.update(cx, |this, cx| {
                if this.visible {
                    this.notify_collection(message, cx);
                } else {
                    this.local.window_notice = Some(message);
                }
            });
        })
        .detach();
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
            InsertionOutcome::ClipboardConflict => {
                format!("{subject} was not pasted because the clipboard changed")
            }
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
        match self.local.mode.as_ref() {
            Some(FeatureMode::Snippets(mode)) => return mode.query().to_owned(),
            Some(FeatureMode::Scripts(mode)) => return mode.query().to_owned(),
            _ => {}
        }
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
        tags: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let Some(driver) = self.driver.as_ref() else {
            return Err("Storage is not available".to_owned());
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return Err("Snippet library is not available".to_owned());
        };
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
                Ok(snippet.id().as_str().to_owned())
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
        tags: Vec<String>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let Ok(id) = SnippetId::parse(id) else {
            return Err("Invalid snippet identity".to_owned());
        };
        let Some(driver) = self.driver.as_ref() else {
            return Err("Storage is not available".to_owned());
        };
        let Some(service) = self.local.snippets.as_mut() else {
            return Err("Snippet library is not available".to_owned());
        };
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
                Ok(snippet.id().as_str().to_owned())
            }
            Err(error) => Err(error.to_string()),
        };
        self.sync_mode_status();
        cx.notify();
        result
    }

    fn confirm_collection_delete(
        &mut self,
        kind: FeatureKind,
        id: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &format!("Delete “{name}”?"),
            Some("This action cannot be undone."),
            &["Cancel", "Delete"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |this, cx| match kind {
                    FeatureKind::Snippets => this.delete_snippet_id(&id, cx),
                    FeatureKind::Scripts => this.delete_script_id(&id, cx),
                    _ => {}
                });
            }
        })
        .detach();
    }

    fn delete_snippet(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.local.snippets.as_ref().and_then(|service| {
            service
                .library()
                .iter()
                .find(|snippet| {
                    snippet.name().eq_ignore_ascii_case(name) || snippet.id().as_str() == name
                })
                .map(|snippet| (snippet.id().as_str().to_owned(), snippet.name().to_owned()))
        });
        match target {
            Some((id, name)) => {
                self.confirm_collection_delete(FeatureKind::Snippets, id, &name, window, cx)
            }
            None => {
                self.status = format!("No snippet named {name:?}");
                self.sync_mode_status();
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
        self.notify_collection(self.status.clone(), cx);
        cx.notify();
    }

    pub(crate) fn refresh_snippet_mode(&mut self) {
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

    pub(crate) fn insert_snippet_and_close(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_composing(cx) {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            self.insert_macos_snippet(id, window, cx);
        }
        #[cfg(target_os = "linux")]
        if let Some(target) = self.local.x11_placement_target.clone() {
            self.insert_x11_snippet(id, target, window, cx);
            return;
        }
        #[cfg(not(target_os = "macos"))]
        if self.insert_snippet(id, cx) {
            if let Ok(command_id) = CommandId::from_parts("snippet", id) {
                self.engine.record_use(&command_id);
                self.resync_search();
            }
            self.finish_quick_action(window, cx);
        }
    }

    #[cfg(target_os = "linux")]
    fn insert_x11_snippet(
        &mut self,
        id: &str,
        target: ansa_platform_api::window::management::X11PlacementTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((snippet, context)) = self.snippet_for_insertion(id, cx) else {
            return;
        };
        let text = match expand_placeholders(snippet.body(), &context) {
            Ok(text) => ClipboardContent::Text(text),
            Err(error) => {
                self.notify_collection(error.to_string(), cx);
                return;
            }
        };
        if let Err(error) = self.dismiss_x11(false, window, cx) {
            self.notify_collection(
                format!("Could not dismiss ANSA: {error}. Choose Copy Snippet."),
                cx,
            );
            return;
        }
        self.local.clipboard_replay_running = true;
        let command = CommandId::from_parts("snippet", id).ok();
        let task = cx.background_executor().spawn(async move {
            ansa_platform_api::window::management::paste_x11_snippet(&target, &text)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.local.clipboard_replay_running = false;
                if let Some(command) = command
                    && matches!(
                        &result,
                        Ok(ansa_platform_api::window::WindowOutcome::Unverified { .. })
                    )
                {
                    this.engine.record_use(&command);
                    this.resync_search();
                }
                let message = window_outcome_message(result);
                this.status.clone_from(&message);
                this.notify_collection(message, cx);
            });
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    fn insert_macos_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        use ansa_platform_api::window::{WindowOutcome, management::insert_macos_selected_text};
        let Some(target) = self.local.macos_placement_target else {
            self.notify_collection(
                "Summon ANSA from the editor with Accessibility granted, or choose Copy Snippet."
                    .into(),
                cx,
            );
            return;
        };
        let Some((snippet, context)) = self.snippet_for_insertion(id, cx) else {
            return;
        };
        let text = match expand_placeholders(snippet.body(), &context) {
            Ok(text) => ClipboardContent::Text(text),
            Err(error) => {
                self.notify_collection(error.to_string(), cx);
                return;
            }
        };
        self.dismiss(false, window, cx);
        if self.visible {
            self.notify_collection(
                "ANSA could not dismiss safely; choose Copy Snippet.".into(),
                cx,
            );
            return;
        }
        let ClipboardContent::Text(text) = &text else {
            unreachable!()
        };
        let result = insert_macos_selected_text(target, text);
        if matches!(
            &result,
            Ok(WindowOutcome::Applied | WindowOutcome::Unverified { .. })
        ) && let Ok(command) = CommandId::from_parts("snippet", id)
        {
            self.engine.record_use(&command);
            self.resync_search();
        }
        let message = match result {
            Ok(WindowOutcome::Applied) => "Snippet inserted and read back".into(),
            Ok(WindowOutcome::Unverified { reason }) => reason,
            Ok(outcome) => format!("{outcome}. Choose Copy Snippet to paste manually."),
            Err(error) => format!("{error}. Choose Copy Snippet to paste manually."),
        };
        self.status.clone_from(&message);
        self.notify_collection(message, cx);
    }

    #[cfg(not(target_os = "macos"))]
    fn insert_snippet(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.paste_snippet(id, true, cx)
    }

    fn copy_snippet(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.paste_snippet(id, false, cx)
    }

    fn snippet_for_insertion(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> Option<(ansa_snippets::Snippet, PlaceholderContext)> {
        if self.local.clipboard_replay_running {
            self.notify_collection("Wait for the current clipboard copy to finish.".into(), cx);
            return None;
        }
        let Ok(id) = SnippetId::parse(id) else {
            self.notify_collection("Invalid snippet identity".into(), cx);
            return None;
        };
        let Some(snippet) = self
            .local
            .snippets
            .as_ref()
            .and_then(|service| service.library().get(&id).cloned())
        else {
            self.notify_collection("Snippet was not found".into(), cx);
            return None;
        };
        let clipboard_text = cx.read_from_clipboard().and_then(|item| item.text());
        let mut context = PlaceholderContext::new(unix_now());
        if let Some(text) = clipboard_text {
            context = context.with_clipboard_text(text);
        }
        Some((snippet, context))
    }

    fn paste_snippet(&mut self, id: &str, insert: bool, cx: &mut Context<Self>) -> bool {
        let Some((snippet, context)) = self.snippet_for_insertion(id, cx) else {
            return false;
        };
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
            #[cfg(windows)]
            let mut host: Box<dyn ansa_clipboard::InsertionHost> = match self.native_handle {
                Some(hwnd) => Box::new(
                    ansa_platform_windows::WindowsInsertionHost::new().with_clipboard_window(hwnd),
                ),
                None => ansa_platform_api::insertion::system_insertion_host(),
            };
            #[cfg(not(windows))]
            let mut host = ansa_platform_api::insertion::system_insertion_host();
            let mut paste = TransactionPaste::new(host.as_mut(), target);
            ansa_snippets::paste_snippet(&mut paste, &snippet, &context, policy, config)
                .map(Some)
                .map_err(|error| error.to_string())
        } else {
            match expand_placeholders(snippet.body(), &context) {
                Ok(text) => {
                    #[cfg(windows)]
                    {
                        use ansa_clipboard::InsertionHost;
                        match self.native_handle {
                            Some(hwnd) => ansa_platform_windows::WindowsInsertionHost::new()
                                .with_clipboard_window(hwnd)
                                .write_clipboard(&ClipboardContent::Text(text))
                                .map(|sequence| Some(InsertionOutcome::Copied { sequence }))
                                .map_err(|error| error.to_string()),
                            None => Err(
                                "Clipboard window is unavailable. Reopen Ansa and try again."
                                    .into(),
                            ),
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        self.notify_collection(
                            "Snippet copy requested — paste manually".into(),
                            cx,
                        );
                        return true;
                    }
                }
                Err(error) => Err(error.to_string()),
            }
        };
        let (message, succeeded) = match outcome {
            Ok(Some(outcome)) => (
                self.status_for_outcome(&outcome, "Snippet"),
                outcome.copied(),
            ),
            Ok(None) => ("Snippet was not copied.".into(), false),
            Err(error) => (format!("Snippet action failed: {error}"), false),
        };
        self.notify_collection(
            if succeeded {
                message
            } else {
                format!("{message}. Retry from the snippet’s Actions menu.")
            },
            cx,
        );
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

    fn delete_script(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.local.scripts.as_ref().and_then(|service| {
            service
                .library()
                .iter()
                .find(|script| script.name.eq_ignore_ascii_case(name) || script.id.as_str() == name)
                .map(|script| (script.id.as_str().to_owned(), script.name.clone()))
        });
        match target {
            Some((id, name)) => {
                self.confirm_collection_delete(FeatureKind::Scripts, id, &name, window, cx)
            }
            None => {
                self.status = format!("No script named {name:?}");
                self.sync_mode_status();
                cx.notify();
            }
        }
    }

    fn delete_script_id(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.script_output_mode().is_some_and(|mode| {
            mode.is_running() && mode.run_state().script_id.as_deref() == Some(id)
        }) {
            self.status = "Cancel this run before deleting the script".to_owned();
            self.sync_mode_status();
            cx.notify();
            return;
        }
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

    pub(crate) fn refresh_script_mode(&mut self) {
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
        self.drain_script_events();
        if self.local.runner.active_runs() > 0 {
            self.status = "A script is already running".to_owned();
            self.sync_mode_status();
            cx.notify();
            return;
        }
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
                if self.script_output_mode().is_none() {
                    self.local.parked_scripts = Some(ScriptsMode::default());
                }
                if let Some(mode) = self.script_output_mode() {
                    let index = mode.visible_rows().position(|row| row.id == id);
                    if let Some(index) = index {
                        mode.select_index(index);
                    }
                    mode.begin_run(id, run.get());
                }
                self.reveal_collection_selection();
                self.status = format!("Running {:?}", script.name);
                if let Ok(command_id) = CommandId::from_parts("script", id) {
                    self.engine.record_use(&command_id);
                    self.resync_search();
                }
                self.start_script_poll(cx);
            }
            Err(error) => {
                self.status = format!("Could not start script: {error}");
                self.notify_collection(self.status.clone(), cx);
            }
        }
        self.sync_mode_status();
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
        self.sync_mode_status();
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
        let output = &self.script_output_scroll;
        let follow_output = output.max_offset().height + output.offset().y <= gpui::px(20.);
        let mut last_line = None;
        while let Some(event) = self.local.runner.try_recv() {
            processed = true;
            let Some(console) = script_console_event(&event) else {
                continue;
            };
            let visible = matches!(self.local.mode, Some(FeatureMode::Scripts(_)));
            if let Some(mode) = self.script_output_mode() {
                mode.handle_event(console);
                if visible {
                    if mode
                        .selected_row()
                        .is_some_and(|row| mode.run_state().script_id.as_deref() == Some(&row.id))
                    {
                        last_line = mode.console().len().checked_sub(1);
                    }
                    self.status = mode.status().to_owned();
                }
            }
        }
        if follow_output && let Some(index) = last_line {
            self.script_output_scroll.scroll_to_item(index);
        }
        processed
    }

    fn script_output_mode(&mut self) -> Option<&mut ScriptsMode> {
        match &mut self.local.mode {
            Some(FeatureMode::Scripts(mode)) => Some(mode),
            _ => self.local.parked_scripts.as_mut(),
        }
    }
}

#[cfg(windows)]
fn clipboard_owner_window(window: &Window) -> Result<std::num::NonZeroIsize, String> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window).map_err(|error| error.to_string())?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err("launcher window handle is unavailable".to_owned());
    };
    Ok(handle.hwnd)
}

#[cfg(windows)]
fn copy_history_content(
    owner: std::num::NonZeroIsize,
    content: &ClipboardContent,
) -> Result<(), String> {
    match content {
        ClipboardContent::Text(text) => ansa_clipboard::write_clipboard_text(owner, text),
        ClipboardContent::Image {
            bytes, encoding, ..
        } => ansa_clipboard::write_clipboard_image(owner, bytes, *encoding),
        ClipboardContent::FileList(paths) => ansa_clipboard::write_clipboard_files(owner, paths),
    }
    .map_err(|error| error.to_string())
}

/// Splits a command line into arguments, honouring single and double quotes
/// and backslash escapes without invoking a shell.
pub(crate) fn split_arguments(input: &str) -> Result<Vec<String>, &'static str> {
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
    if quote.is_some() {
        return Err("Close the quoted argument before saving.");
    }
    if started {
        arguments.push(current);
    }
    Ok(arguments)
}

pub(crate) fn quote_arguments(arguments: &[String]) -> String {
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

fn duplicate_name(name: &str, max_chars: usize) -> String {
    let prefix: String = name.chars().take(max_chars - " Copy".len()).collect();
    format!("{} Copy", prefix.trim_end())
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
        ClipboardTypeFilter::Files => "Filter: Files",
    }
}

fn clipboard_flag(driver: &ansa_alpha::DailyDriver, key: SettingKey) -> bool {
    matches!(
        driver.get_setting(key),
        Ok(Some(snapshot)) if matches!(snapshot.value, SettingValue::Bool(true))
    )
}

fn parse_window_action(action: &str) -> Option<WindowAction> {
    if action.is_empty() {
        Some(WindowAction::Focus)
    } else {
        WindowAction::parse(action)
    }
}

fn is_window_catalog(query: &str) -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "macos"))
        && query.split_once(' ').is_some_and(|(first, rest)| {
            first.eq_ignore_ascii_case("window")
                && rest
                    .split(' ')
                    .next()
                    .is_some_and(|next| next.eq_ignore_ascii_case("management"))
        })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn no_unix_target() -> ansa_platform_api::window::WindowError {
    ansa_platform_api::window::WindowError::Denied {
        reason: "no eligible foreground window".into(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn window_outcome_message(
    result: Result<
        ansa_platform_api::window::WindowOutcome,
        ansa_platform_api::window::WindowError,
    >,
) -> String {
    match result {
        Ok(ansa_platform_api::window::WindowOutcome::Applied) => {
            "Window change observed".to_owned()
        }
        Ok(outcome) => outcome.to_string(),
        Err(error) => error.to_string(),
    }
}

#[cfg(windows)]
fn legacy_window_operation(action: WindowAction) -> Operation {
    let id = match action {
        WindowAction::Focus => return Operation::Focus,
        WindowAction::Minimize => return Operation::Minimize,
        WindowAction::Maximize => return Operation::Maximize,
        WindowAction::Restore => return Operation::Restore,
        WindowAction::Center => "center",
        WindowAction::LeftHalf => "left-half",
        WindowAction::RightHalf => "right-half",
        WindowAction::TopHalf => "top-half",
        WindowAction::BottomHalf => "bottom-half",
        WindowAction::NextDisplay => "next-display",
        WindowAction::PreviousDisplay => "previous-display",
    };
    window_management::command(id)
        .expect("legacy action maps to a built-in")
        .operation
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
        assert_eq!(
            feature_prefix("Window Management Settings"),
            None,
            "the settings command must not open an empty window browser"
        );
        assert_eq!(
            feature_prefix("Window Management"),
            Some((FeatureKind::Windows, ""))
        );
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
    fn arguments_split_quotes_and_escapes_without_a_shell() {
        assert_eq!(
            split_arguments(r#"one "two words" 'three words' four\ five"#).unwrap(),
            vec!["one", "two words", "three words", "four five"]
        );
        assert_eq!(split_arguments("").unwrap(), Vec::<String>::new());
        assert_eq!(split_arguments(r#""""#).unwrap(), vec![""]);
        assert!(split_arguments(r#"one "two words"#).is_err());
        assert_eq!(
            split_arguments(r"C:\temp\file.txt --flag").unwrap(),
            vec![r"C:\temp\file.txt", "--flag"]
        );
        let arguments = vec![
            "two words".to_owned(),
            r"C:\temp\a b".to_owned(),
            "plain".to_owned(),
        ];
        assert_eq!(
            split_arguments(&quote_arguments(&arguments)).unwrap(),
            arguments
        );
    }

    #[test]
    fn forms_expose_the_expected_fields() {
        let snippet = FeatureForm::new(
            FormKind::Snippet {
                id: None,
                duplicate: false,
            },
            vec![String::new(); 4],
            Vec::new(),
            3,
        );
        assert_eq!(snippet.field_labels().len(), 4);
        assert!(snippet.is_snippet());
        assert_eq!(snippet.title(), "Create Snippet");

        let script = FeatureForm::new(
            FormKind::Script {
                id: Some("id".to_owned()),
                duplicate: false,
            },
            vec![String::new(); 6],
            Vec::new(),
            2,
        );
        assert_eq!(script.field_labels().len(), 6);
        assert!(!script.is_snippet());
        assert_eq!(script.title(), "Edit Script");
    }
}
