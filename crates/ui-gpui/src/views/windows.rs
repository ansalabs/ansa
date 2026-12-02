#![allow(dead_code)] // A0 integration: the shell renders and keys this model; wiring lands with A0.
//! Window actions view model.
//!
//! A GPUI-free list model for the window picker: bounded rows, a query filter,
//! a selected index, the action list, and a truthful status line. Native work
//! stays in `ansa-platform-api::window`; this view never reaches into the
//! launcher shell or a native handle.

use super::FeatureView;
use ansa_platform_api::window::{
    WindowAction, WindowInfo, WindowOutcome, list_windows,
    management::{COMMANDS, Operation},
    perform_window_action,
};

pub(crate) const VIEW: FeatureView = FeatureView {
    id: "windows",
    title: "Switch Windows",
    record_kind: None,
    state: "Searchable application windows and a Windows command catalog with contextual actions",
    owner: "views/windows.rs",
};

/// One display row in the window picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowRow {
    /// Opaque id accepted by `perform_window_action`.
    pub(crate) id: u64,
    pub(crate) pid: u32,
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
    pub(crate) operation: Option<Operation>,
    pub(crate) icon_source: Option<String>,
    pub(crate) command_id: Option<String>,
    pub(crate) shortcut: String,
    pub(crate) frequent: bool,
}

impl WindowRow {
    fn from_info(info: &WindowInfo) -> Self {
        Self {
            id: info.id,
            pid: info.pid,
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
            operation: None,
            icon_source: None,
            command_id: None,
            shortcut: String::new(),
            frequent: false,
        }
    }

    fn matches(&self, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        let query = query.to_lowercase();
        let text = format!(
            "{} {} {} {}",
            self.title, self.app, self.state, self.display
        )
        .to_lowercase();
        if self.command_id.is_some() {
            return query.split_whitespace().all(|word| text.contains(word));
        }
        if text.contains(&query) {
            return true;
        }
        [&self.title, &self.app].into_iter().any(|field| {
            let field = field.to_lowercase();
            let mut chars = field.chars();
            query
                .chars()
                .filter(|c| !c.is_whitespace())
                .all(|c| chars.any(|part| part == c))
        })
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
    pub(crate) catalog: bool,
    #[cfg(windows)]
    pub(crate) targets:
        std::collections::HashMap<u64, ansa_platform_api::window::management::Target>,
}

impl WindowMode {
    /// Creates the mode and takes an initial native snapshot.
    pub(crate) fn open(catalog: bool) -> Self {
        let mut mode = Self {
            all: Vec::new(),
            rows: Vec::new(),
            query: String::new(),
            selected: 0,
            status: "Enumerating windows...".to_owned(),
            catalog,
            #[cfg(windows)]
            targets: Default::default(),
        };
        if catalog {
            mode.status = "Window Management".into();
            mode.all = COMMANDS
                .iter()
                .chain(
                    (!cfg!(windows))
                        .then_some(ansa_platform_api::window::management::UNIX_COMMANDS)
                        .into_iter()
                        .flatten(),
                )
                .enumerate()
                .map(|(index, definition)| WindowRow {
                    id: index as u64,
                    pid: 0,
                    title: definition.title.into(),
                    app: definition.alias.into(),
                    display: definition.family.into(),
                    state: "",
                    focused: false,
                    operation: Some(definition.operation),
                    icon_source: None,
                    command_id: Some(definition.id.into()),
                    shortcut: String::new(),
                    frequent: false,
                })
                .collect();
            mode.rebuild_rows();
        } else if !cfg!(windows) {
            mode.refresh();
        }
        mode
    }

    #[cfg(windows)]
    pub(crate) fn configure_catalog(
        &mut self,
        settings: &ansa_alpha::window_settings::WindowSettings,
        usage: impl Fn(&str) -> u32,
    ) {
        if !self.catalog {
            return;
        }
        let mut next = Self::open(true).all;
        for (id, title, description) in [
            ("move-exact", "Move Window", "Set a work-area position"),
            ("resize-exact", "Resize Window", "Set a width and height"),
            (
                "window-grid",
                "Toggle Window Grid",
                "Select a rectangular region",
            ),
            (
                "choose-display",
                "Move to Display",
                "Choose a destination display",
            ),
        ] {
            let family = if id == "choose-display" {
                "Display Management"
            } else {
                "Size and Position"
            };
            let index = next
                .iter()
                .rposition(|row| row.display == family)
                .map_or(next.len(), |index| index + 1);
            next.insert(index, catalog_row(id, title, description, family, None));
        }
        for (id, title, description) in [
            (
                "new-preset",
                "Create Window Management Command",
                "Define a window position",
            ),
            (
                "capture-layout",
                "Save Current Window Layout",
                "Capture your current arrangement",
            ),
            (
                "new-layout",
                "Create Window Layout",
                "Start with an empty arrangement",
            ),
            ("settings", "Window Management Settings", "Gaps and cycling"),
        ] {
            let family = if id.contains("layout") {
                "Saved Layouts"
            } else if id == "settings" {
                "Preferences"
            } else {
                "Custom Commands"
            };
            next.push(catalog_row(id, title, description, family, None));
        }
        next.extend(settings.presets.iter().map(|(id, preset)| {
            let operation = ansa_platform_api::window::management::Region::from_edges(preset.edges)
                .map(Operation::Tile);
            catalog_row(
                id,
                &preset.name,
                "Custom placement",
                "Custom Commands",
                operation,
            )
        }));
        next.extend(settings.layouts.iter().map(|(id, layout)| {
            catalog_row(
                id,
                &layout.name,
                &format!("{} windows", layout.windows.len()),
                "Saved Layouts",
                None,
            )
        }));
        let next_family = ["Custom Commands", "Saved Layouts", "Preferences"];
        next.sort_by_key(|row| {
            next_family
                .iter()
                .position(|family| *family == row.display)
                .map_or(0, |index| index + 1)
        });
        for row in &mut next {
            if let Some(operation @ (Operation::Tile(_) | Operation::Preset { .. })) = row
                .command_id
                .as_deref()
                .and_then(|id| settings.operation(id))
            {
                row.operation = Some(operation);
            }
            let Some(prefs) = row
                .command_id
                .as_ref()
                .and_then(|id| settings.commands.get(id))
            else {
                continue;
            };
            if !prefs.alias.is_empty() {
                row.app = prefs.alias.clone();
            }
            row.shortcut = prefs.hotkey.clone();
            if prefs.disabled {
                row.state = "disabled";
            }
        }
        let frequent = |row: &WindowRow| {
            let id = row.command_id.as_deref().unwrap_or_default();
            row.state != "disabled"
                && (settings
                    .commands
                    .get(id)
                    .is_some_and(|entry| entry.favorite)
                    || usage(id) >= 2)
        };
        next.sort_by_key(|row| !frequent(row));
        for (index, row) in next.iter_mut().enumerate() {
            row.id = index as u64;
            row.frequent = frequent(row);
        }
        self.all = next;
        self.rebuild_rows();
    }

    #[cfg(windows)]
    pub(crate) fn checked_snapshot(
        active: Option<u64>,
    ) -> Result<Vec<(WindowRow, ansa_platform_api::window::management::Target)>, String> {
        use ansa_platform_api::window::management::{capture_window, icon_source};
        let mut windows = list_windows().map_err(|error| error.to_string())?;
        windows.sort_by_key(|row| Some(row.id) != active);
        Ok(windows
            .into_iter()
            .filter_map(|info| {
                let target = capture_window(info.id, info.pid)?;
                let mut row = WindowRow::from_info(&info);
                row.focused = Some(info.id) == active || row.focused;
                row.icon_source = icon_source(&target);
                Some((row, target))
            })
            .collect())
    }

    #[cfg(windows)]
    pub(crate) fn replace_snapshot(
        &mut self,
        snapshot: Result<Vec<(WindowRow, ansa_platform_api::window::management::Target)>, String>,
    ) {
        match snapshot {
            Ok(rows) => {
                self.all.clear();
                self.targets.clear();
                for (row, target) in rows {
                    self.targets.insert(row.id, target);
                    self.all.push(row);
                }
                self.status = format!("{} open windows", self.all.len());
                self.rebuild_rows();
            }
            Err(reason) => self.status = reason,
        }
    }

    #[cfg(windows)]
    pub(crate) fn replace_fixture(
        &mut self,
        windows: impl IntoIterator<Item = (WindowInfo, Option<String>)>,
    ) {
        self.all = windows
            .into_iter()
            .map(|(info, icon)| {
                let mut row = WindowRow::from_info(&info);
                row.icon_source = icon;
                row
            })
            .collect();
        self.status = format!("{} open windows", self.all.len());
        self.rebuild_rows();
    }

    /// Re-enumerates windows, preserving the current query.
    pub(crate) fn refresh(&mut self) {
        match list_windows() {
            Ok(windows) => {
                self.all = windows.iter().map(WindowRow::from_info).collect();
                self.all.sort_by_key(|row| !row.focused);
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn configure_unix_catalog(
        &mut self,
        ids: &[&str],
        settings: &ansa_alpha::window_settings::WindowSettings,
    ) {
        let mut rows = Self::open(true).all;
        rows.retain_mut(|row| {
            let Some(id) = row.command_id.as_deref().filter(|id| ids.contains(id)) else {
                return false;
            };
            row.operation = settings.operation(id);
            if let Some(prefs) = settings
                .commands
                .get(id)
                .filter(|prefs| !prefs.alias.is_empty())
            {
                row.app = prefs.alias.clone();
            }
            row.operation.is_some()
        });
        if !ids.is_empty() {
            rows.extend(settings.presets.iter().filter_map(|(id, preset)| {
                Some(catalog_row(
                    id,
                    &preset.name,
                    "Custom placement",
                    "Custom Commands",
                    Some(settings.operation(id)?),
                ))
            }));
        }
        if ids.contains(&"left-half") {
            rows.push(catalog_row(
                "settings",
                "Window Management Settings",
                "Gaps, cycling, and display scaling",
                "Window Management",
                None,
            ));
            rows.push(catalog_row(
                "capture-layout",
                "Save Current Window Layout",
                "Capture open windows and work areas",
                "Saved Window Layouts",
                None,
            ));
            rows.extend(
                settings
                    .layouts
                    .iter()
                    .filter(|(id, _)| {
                        !settings
                            .commands
                            .get(*id)
                            .is_some_and(|entry| entry.disabled)
                    })
                    .map(|(id, layout)| {
                        catalog_row(
                            id,
                            &layout.name,
                            "Apply saved window layout",
                            "Saved Window Layouts",
                            None,
                        )
                    }),
            );
        }
        self.all = rows;
        self.status = if !ids.is_empty() {
            "Window Management".into()
        } else {
            "No window commands are available. Grant Accessibility on macOS or use the summon shortcut on a compatible X11 desktop.".into()
        };
        self.rebuild_rows();
    }

    #[cfg(not(windows))]
    pub(crate) fn use_catalog_artwork(&mut self, entries: &[ansa_platform_api::AppEntry]) {
        // Wayland app IDs commonly match desktop file names. Prefer that
        // exact identity, then consider only an unambiguous catalog label.
        let mut icons = std::collections::HashMap::new();
        #[cfg(target_os = "linux")]
        let mut desktop_icons = std::collections::HashMap::new();
        for entry in entries {
            if entry.broken.is_none() {
                icons
                    .entry(entry.title.to_lowercase())
                    .and_modify(|source| *source = None)
                    .or_insert(entry.icon_source.as_deref());
                #[cfg(target_os = "linux")]
                if let Some(id) = std::path::Path::new(&entry.path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".desktop"))
                {
                    desktop_icons
                        .entry(id.to_owned())
                        .and_modify(|source| *source = None)
                        .or_insert(entry.icon_source.as_deref());
                }
            }
        }
        for row in &mut self.all {
            let label = || icons.get(&row.app.to_lowercase()).copied().flatten();
            #[cfg(target_os = "linux")]
            let artwork = desktop_icons
                .get(row.app.strip_suffix(".desktop").unwrap_or(&row.app))
                .copied()
                .unwrap_or_else(label);
            #[cfg(not(target_os = "linux"))]
            let artwork = label();
            row.icon_source = artwork.map(str::to_owned);
        }
        self.rebuild_rows();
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

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn catalog_row(
    id: &str,
    title: &str,
    app: &str,
    family: &str,
    operation: Option<Operation>,
) -> WindowRow {
    WindowRow {
        pid: 0,
        id: 0,
        title: title.into(),
        app: app.into(),
        state: "",
        display: family.into(),
        focused: false,
        operation,
        icon_source: None,
        command_id: Some(id.into()),
        shortcut: String::new(),
        frequent: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ansa_platform_api::window::WindowState;

    fn row(id: u64, title: &str, app: &str) -> WindowRow {
        WindowRow {
            pid: 0,
            id,
            title: title.to_owned(),
            app: app.to_owned(),
            state: WindowState::Normal.label(),
            display: "display 1".to_owned(),
            focused: false,
            operation: None,
            icon_source: None,
            command_id: None,
            shortcut: String::new(),
            frequent: false,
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
            ..WindowMode::open(false)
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
            ..WindowMode::open(false)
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
            ..WindowMode::open(false)
        };
        assert_eq!(mode.actions().len(), 11);
        assert!(mode.actions().contains(&WindowAction::Focus));
        assert!(mode.actions().contains(&WindowAction::NextDisplay));
        assert!(mode.actions().contains(&WindowAction::Restore));
    }
}
