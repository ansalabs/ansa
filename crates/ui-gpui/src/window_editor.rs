use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use ansa_alpha::window_settings::{
    self, CommandPreferences, CustomCommand, LayoutWindow, SavedLayout, WindowSettings,
};
use ansa_platform_api::window::management::{self, Preferences, PresetGeometry, Region};
use ansa_platform_api::window::{WindowOutcome, WorkArea};
use ansa_platform_windows::{HotkeyRegistration, ShortcutChord};
use gpui::{Div, FontWeight, KeyDownEvent};

use crate::visual::{self, Palette};
use crate::*;

#[derive(Debug, Default)]
pub(crate) struct WindowConfig {
    pub(crate) settings: WindowSettings,
    revision: Option<u64>,
    loaded: bool,
    pub(crate) editor: Option<Editor>,
    editor_version: u64,
    hotkeys: BTreeMap<String, (String, HotkeyRegistration)>,
    runtime: Arc<Mutex<WindowSettings>>,
    feedback: Arc<Mutex<Option<String>>>,
    hotkey_sender: Option<async_channel::Sender<HotkeyIntent>>,
}

#[derive(Debug)]
struct HotkeyIntent {
    id: String,
    chord: String,
    target: Option<management::Target>,
    captured: std::time::Instant,
}

#[derive(Debug)]
pub(crate) enum EditorKind {
    Settings,
    Command(String),
    Preset(Option<String>),
    Layout(Option<String>, Vec<LayoutWindow>),
    Exact(management::Target, bool, [i32; 2]),
    Grid(management::Target, WorkArea, GridSelection),
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GridSelection {
    anchor: [u8; 2],
    cursor: [u8; 2],
    extending: bool,
}

impl GridSelection {
    fn region(self) -> Region {
        let [ax, ay] = self.anchor;
        let [x, y] = self.cursor;
        Region::from_edges([
            ax.min(x) * 20,
            ay.min(y) * 30,
            (ax.max(x) + 1) * 20,
            (ay.max(y) + 1) * 30,
        ])
        .expect("the grid selection is bounded")
    }
}

#[derive(Debug)]
pub(crate) struct Editor {
    kind: EditorKind,
    title: String,
    fields: Vec<(&'static str, String)>,
    toggles: Vec<(&'static str, bool)>,
    recording: bool,
    error: Option<String>,
    selected: usize,
    displays: Vec<management::DisplayInfo>,
}

impl WindowConfig {
    pub(crate) fn preferences(&self) -> Preferences {
        preferences(&self.settings)
    }

    pub(crate) fn take_hotkey_feedback(&self) -> Option<String> {
        self.feedback.lock().ok()?.take()
    }

    fn prepare_hotkeys(
        &self,
        next: &WindowSettings,
    ) -> Result<BTreeMap<String, (String, HotkeyRegistration)>, String> {
        let mut staged = BTreeMap::new();
        let mut chords = HashSet::new();
        for (id, preference) in &next.commands {
            if preference.disabled
                || preference.hotkey.is_empty()
                || (next.operation(id).is_none() && !next.layouts.contains_key(id))
            {
                continue;
            }
            let chord =
                ShortcutChord::parse(&preference.hotkey).map_err(|error| error.to_string())?;
            if !chords.insert(chord.canonical()) {
                return Err(format!("{chord} is already assigned to a window command"));
            }
            if self
                .hotkeys
                .get(id)
                .is_some_and(|(key, _)| key == &chord.canonical())
            {
                continue;
            }
            let registration = self.register_hotkey(id, &chord)?;
            staged.insert(id.clone(), (chord.canonical(), registration));
        }
        Ok(staged)
    }

    fn register_hotkey(
        &self,
        id: &str,
        chord: &ShortcutChord,
    ) -> Result<HotkeyRegistration, String> {
        let sender = self
            .hotkey_sender
            .clone()
            .ok_or("Window hotkey worker is unavailable")?;
        let feedback = self.feedback.clone();
        let id = id.to_owned();
        let canonical = chord.canonical();
        HotkeyRegistration::register_chord(*chord, move || {
            let intent = HotkeyIntent {
                id: id.clone(),
                chord: canonical.clone(),
                target: management::capture_foreground(),
                captured: std::time::Instant::now(),
            };
            if sender.try_send(intent).is_err()
                && let Ok(mut slot) = feedback.lock()
            {
                *slot = Some("Window shortcuts are busy. Try again.".into());
            }
        })
        .map_err(|error| format!("{chord}: {error}"))
    }

    fn start_hotkey_worker(&mut self, cx: &App) {
        let (sender, receiver) = async_channel::bounded::<HotkeyIntent>(24);
        self.hotkey_sender = Some(sender);
        let runtime = self.runtime.clone();
        let feedback = self.feedback.clone();
        cx.background_executor()
            .spawn(async move {
                while let Ok(intent) = receiver.recv().await {
                    if intent.captured.elapsed() > std::time::Duration::from_secs(2) {
                        if let Ok(mut slot) = feedback.lock() {
                            *slot = Some("A queued window shortcut expired. Try again.".into());
                        }
                        continue;
                    }
                    let Ok(settings) = runtime.lock().map(|value| value.clone()) else {
                        break;
                    };
                    if !settings
                        .commands
                        .get(&intent.id)
                        .is_some_and(|entry| !entry.disabled && entry.hotkey == intent.chord)
                    {
                        continue;
                    }
                    let result = if let Some(layout) = settings.layouts.get(&intent.id) {
                        window_settings::apply_layout(layout)
                    } else if let Some(operation) = settings.operation(&intent.id) {
                        intent
                            .target
                            .as_ref()
                            .ok_or_else(|| "No eligible foreground window".to_owned())
                            .and_then(|target| {
                                management::apply(target, operation, preferences(&settings))
                                    .map_err(|error| error.to_string())
                            })
                            .and_then(outcome_result)
                    } else {
                        continue;
                    };
                    if let Err(error) = result
                        && let Ok(mut slot) = feedback.lock()
                    {
                        *slot = Some(error);
                    }
                }
            })
            .detach();
    }

    fn install(
        &mut self,
        next: WindowSettings,
        staged: BTreeMap<String, (String, HotkeyRegistration)>,
    ) {
        if let Ok(mut runtime) = self.runtime.lock() {
            *runtime = next.clone();
        }
        self.hotkeys.retain(|id, (chord, _)| {
            next.commands
                .get(id)
                .is_some_and(|entry| !entry.disabled && &entry.hotkey == chord)
        });
        self.hotkeys.extend(staged);
        self.settings = next;
    }
}

impl Editor {
    pub(crate) fn primary(&self) -> &'static str {
        match &self.kind {
            EditorKind::Grid(..) => "Apply Layout",
            EditorKind::Exact(_, true, _) => "Resize Window",
            EditorKind::Exact(_, false, _) => "Move Window",
            _ => "Save",
        }
    }

    fn toggle(&mut self, index: usize) {
        let Some((_, value)) = self.toggles.get_mut(index) else {
            return;
        };
        *value = !*value;
        if *value && matches!(self.kind, EditorKind::Settings) && matches!(index, 1 | 2) {
            self.toggles[3 - index].1 = false;
        }
    }
}

fn preferences(settings: &WindowSettings) -> Preferences {
    Preferences {
        gaps: settings.gaps(),
        cycle_fractions: settings.cycle_fractions,
        cycle_displays: settings.cycle_displays,
        scale_on_display: settings.scale_on_display,
        resize_increment: settings.resize_increment,
        movement_increment: settings.movement_increment,
    }
}

fn outcome_result(outcome: WindowOutcome) -> Result<(), String> {
    match outcome {
        WindowOutcome::Applied => Ok(()),
        other => Err(other.to_string()),
    }
}

impl Launcher {
    pub(crate) fn load_window_settings(&mut self, cx: &mut Context<Self>) {
        let config = &mut self.local.window_config;
        if config.loaded || self.smoke_fixture {
            return;
        }
        let Some(driver) = self.driver.as_ref() else {
            return;
        };
        config.loaded = true;
        match WindowSettings::load(driver) {
            Ok((settings, revision)) => {
                config.start_hotkey_worker(cx);
                config.revision = revision;
                let mut staged = BTreeMap::new();
                let mut failure = None;
                for (id, entry) in &settings.commands {
                    if entry.disabled
                        || entry.hotkey.is_empty()
                        || (settings.operation(id).is_none() && !settings.layouts.contains_key(id))
                    {
                        continue;
                    }
                    let result = ShortcutChord::parse(&entry.hotkey)
                        .map_err(|error| error.to_string())
                        .and_then(|chord| {
                            config
                                .register_hotkey(id, &chord)
                                .map(|registration| (chord.canonical(), registration))
                        });
                    match result {
                        Ok(binding) => {
                            staged.insert(id.clone(), binding);
                        }
                        Err(error) => failure = Some(error),
                    }
                }
                config.install(settings, staged);
                for (id, preference) in &config.settings.commands {
                    if preference.favorite
                        && let Ok(id) = CommandId::from_parts("window", id)
                    {
                        self.engine.set_favorite(&id, true);
                    }
                }
                if let Some(error) = failure {
                    self.notify_collection(format!("Window hotkey unavailable: {error}"), cx);
                }
            }
            Err(error) => self.notify_collection(error, cx),
        }
    }

    pub(crate) fn execute_window_command(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match id {
            "settings" => self.open_window_editor(EditorKind::Settings, window, cx),
            "new-preset" => self.open_window_editor(EditorKind::Preset(None), window, cx),
            "presets" => self.set_window_query("window management ", window, cx),
            "layouts" => self.set_window_query("window management saved layouts", window, cx),
            "capture-layout" => self.capture_window_layout(window, cx),
            "new-layout" => {
                self.open_window_editor(EditorKind::Layout(None, Vec::new()), window, cx)
            }
            "move-exact" => {
                self.open_exact_window_editor(self.previous_target.clone(), false, window, cx)
            }
            "resize-exact" => {
                self.open_exact_window_editor(self.previous_target.clone(), true, window, cx)
            }
            "choose-display" => self.open_display_picker(window, cx),
            "window-grid" => {
                self.open_geometry_editor(self.previous_target.clone(), None, window, cx)
            }
            _ => {
                let settings = &self.local.window_config.settings;
                if settings
                    .commands
                    .get(id)
                    .is_some_and(|prefs| prefs.disabled)
                {
                    self.notify_collection("This window command is disabled.".into(), cx);
                } else if let Some(layout) = settings.layouts.get(id).cloned() {
                    self.apply_saved_layout(layout, window, cx);
                } else if let Some(operation) = settings.operation(id) {
                    self.run_window_operation(self.previous_target.clone(), operation, window, cx);
                }
            }
        }
    }

    pub(crate) fn open_exact_window_editor(
        &mut self,
        target: Option<management::Target>,
        resize: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_geometry_editor(target, Some(resize), window, cx);
    }

    fn open_geometry_editor(
        &mut self,
        target: Option<management::Target>,
        resize: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = target else {
            self.notify_collection("No eligible target window.".into(), cx);
            return;
        };
        let invocation = self.local.invocation;
        let token = self.engine.query_token();
        let task = cx.background_executor().spawn(async move {
            management::capture_placement(&target).map(|(frame, work, _)| (target, frame, work))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.visible
                    || invocation != this.local.invocation
                    || token != this.engine.query_token()
                {
                    return;
                }
                match result {
                    Ok((target, frame, work)) => {
                        let editor = match resize {
                            Some(true) => EditorKind::Exact(
                                target,
                                true,
                                [frame.width as i32, frame.height as i32],
                            ),
                            Some(false) => EditorKind::Exact(
                                target,
                                false,
                                [frame.x - work.x, frame.y - work.y],
                            ),
                            None => EditorKind::Grid(target, work, GridSelection::default()),
                        };
                        this.open_window_editor(editor, window, cx);
                    }
                    Err(error) => this.notify_collection(error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    pub(crate) fn configure_window_command(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &self.local.window_config.settings;
        let kind = if settings.presets.contains_key(&id) {
            EditorKind::Preset(Some(id))
        } else if let Some(layout) = settings.layouts.get(&id) {
            EditorKind::Layout(Some(id), layout.windows.clone())
        } else {
            EditorKind::Command(id)
        };
        self.open_window_editor(kind, window, cx);
    }

    pub(crate) fn toggle_window_favorite(&mut self, id: &str, cx: &mut Context<Self>) {
        let mut next = self.local.window_config.settings.clone();
        let preferences = next.commands.entry(id.to_owned()).or_default();
        preferences.favorite = !preferences.favorite;
        let favorite = preferences.favorite;
        match self.commit_window_settings(next) {
            Ok(()) => {
                if let Ok(id) = CommandId::from_parts("window", id) {
                    self.engine.set_favorite(&id, favorite);
                    self.resync_search();
                }
                self.update_window_catalog();
                self.notify_collection(
                    if favorite {
                        "Added to favorites"
                    } else {
                        "Removed from favorites"
                    }
                    .into(),
                    cx,
                );
            }
            Err(error) => self.notify_collection(error, cx),
        }
    }

    fn capture_window_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let invocation = self.local.invocation;
        let token = self.engine.query_token();
        let task = cx
            .background_executor()
            .spawn(async { window_settings::capture_layout() });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.local.invocation != invocation
                    || token != this.engine.query_token()
                    || !this.visible
                {
                    return;
                }
                match result {
                    Ok(entries) if !entries.is_empty() => {
                        this.open_window_editor(EditorKind::Layout(None, entries), window, cx)
                    }
                    Ok(_) => this.notify_collection("No eligible windows to capture.".into(), cx),
                    Err(error) => this.notify_collection(error, cx),
                }
            });
        })
        .detach();
    }

    fn apply_saved_layout(
        &mut self,
        layout: SavedLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss(true, window, cx);
        if self.visible {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async move { window_settings::apply_layout(&layout) });
        cx.spawn(async move |this, cx| {
            if let Err(message) = task.await {
                let _ = this.update(cx, |this, cx| {
                    if this.visible {
                        this.notify_collection(message, cx);
                    } else {
                        this.local.window_notice = Some(message);
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn open_window_editor(
        &mut self,
        kind: EditorKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_window_query("window management ", window, cx);
        let settings = &self.local.window_config.settings;
        let preference = |id: Option<&str>| {
            id.and_then(|id| settings.commands.get(id))
                .cloned()
                .unwrap_or_default()
        };
        let (title, fields, toggles) = match &kind {
            EditorKind::Settings => {
                let [h, v, screen_h, screen_v] = settings.gaps;
                let [aw, ah] = settings.almost_maximize.unwrap_or([90, 90]);
                let [rw, rh] = settings.reasonable_size.unwrap_or([70, 70]);
                let resize = settings.resize_increment.unwrap_or(80);
                let movement = settings.movement_increment;
                (
                    "Window Management Settings".into(),
                    vec![
                        ("Horizontal window gap (px)", h.to_string()),
                        ("Vertical window gap (px)", v.to_string()),
                        ("Horizontal screen gap (px)", screen_h.to_string()),
                        ("Vertical screen gap (px)", screen_v.to_string()),
                        ("Almost Maximize width, height (%)", format!("{aw}, {ah}")),
                        ("Reasonable Size width, height (%)", format!("{rw}, {rh}")),
                        (
                            "Resize step, move step (px; 0 move = edge)",
                            format!("{resize}, {movement}"),
                        ),
                    ],
                    vec![
                        ("Enable gaps", settings.gaps_enabled),
                        ("Cycle Left / Right Half", settings.cycle_fractions),
                        ("Cycle through displays", settings.cycle_displays),
                        ("Scale on target display", settings.scale_on_display),
                    ],
                )
            }
            EditorKind::Command(id) => {
                let prefs = preference(Some(id));
                let title =
                    management::command(id).map_or("Window command", |definition| definition.title);
                (
                    title.into(),
                    vec![
                        ("Search alias", prefs.alias),
                        ("Global shortcut", prefs.hotkey),
                    ],
                    vec![("Enabled", !prefs.disabled)],
                )
            }
            EditorKind::Preset(id) => {
                let prefs = preference(id.as_deref());
                let preset = id.as_ref().and_then(|id| settings.presets.get(id));
                let geometry = preset.map_or_else(|| "0, 0, 50, 100".into(), preset_geometry);
                (
                    if id.is_some() {
                        "Edit Window Command"
                    } else {
                        "Create Window Command"
                    }
                    .into(),
                    vec![
                        (
                            "Name",
                            preset.map_or_else(String::new, |value| value.name.clone()),
                        ),
                        ("Search alias", prefs.alias),
                        ("Global shortcut", prefs.hotkey),
                        ("X/Y offset, width, height (% or px)", geometry),
                        (
                            "Anchor (e.g. Top Left, Center, Bottom Right)",
                            preset.map_or_else(String::new, |value| value.anchor.clone()),
                        ),
                        (
                            "Display work area (blank = target display)",
                            preset
                                .and_then(|value| value.display)
                                .map_or_else(String::new, rect_text),
                        ),
                    ],
                    vec![
                        ("Enabled", !prefs.disabled),
                        (
                            "Use window and screen gaps",
                            preset.is_none_or(|value| !value.ignore_gaps),
                        ),
                    ],
                )
            }
            EditorKind::Layout(id, entries) => {
                let prefs = preference(id.as_deref());
                let name = id
                    .as_ref()
                    .and_then(|id| settings.layouts.get(id))
                    .map_or_else(String::new, |value| value.name.clone());
                let mut fields = vec![
                    ("Layout name", name),
                    ("Search alias", prefs.alias),
                    ("Global shortcut", prefs.hotkey),
                ];
                fields.extend(layout_fields(entries.first()));
                (
                    "Edit Window Layout".into(),
                    fields,
                    vec![("Enabled", !prefs.disabled)],
                )
            }
            EditorKind::Exact(_, resize, [a, b]) => {
                let (title, fields) = if *resize {
                    ("Resize Window", ["Width (px)", "Height (px)"])
                } else {
                    (
                        "Move Window",
                        ["X from work-area edge (px)", "Y from work-area edge (px)"],
                    )
                };
                (
                    title.into(),
                    vec![(fields[0], a.to_string()), (fields[1], b.to_string())],
                    Vec::new(),
                )
            }
            EditorKind::Grid(_, work, grid) => (
                format!(
                    "Window Grid · {} × {} at {}, {}",
                    work.width, work.height, work.x, work.y
                ),
                vec![(
                    "X, Y, width, height (%)",
                    percent_text(grid.region().edges()),
                )],
                Vec::new(),
            ),
        };
        self.local.window_menu = None;
        self.local.window_config.editor_version =
            self.local.window_config.editor_version.wrapping_add(1);
        let displays = if matches!(kind, EditorKind::Preset(_)) {
            management::displays().unwrap_or_default()
        } else {
            Vec::new()
        };
        self.local.window_config.editor = Some(Editor {
            kind,
            title,
            fields,
            toggles,
            recording: false,
            error: None,
            selected: 0,
            displays,
        });
        self.populate_window_fields(window, cx);
        compat::focus(window, &self.form_inputs[0].focus_handle(cx), cx);
        cx.notify();
    }

    fn populate_window_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.local.window_config.editor.as_ref() else {
            return;
        };
        for (index, (label, value)) in editor.fields.clone().into_iter().enumerate() {
            self.form_inputs[index].update(cx, |input, cx| {
                input.set_visible_lines(1, cx);
                input.set_fill_height(false, cx);
                input.set_placeholder(label, cx);
                input.set_value(&value, window, cx);
            });
        }
    }

    pub(crate) fn window_field_changed(&mut self, index: usize, value: &str) -> bool {
        let Some(editor) = self.local.window_config.editor.as_mut() else {
            return false;
        };
        if let Some((_, text)) = editor.fields.get_mut(index) {
            *text = value.to_owned();
        }
        editor.error = None;
        true
    }

    pub(crate) fn window_editor_tab(
        &self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self.local.window_config.editor.as_ref() else {
            return false;
        };
        let current = (0..editor.fields.len())
            .find(|&index| self.form_inputs[index].focus_handle(cx).is_focused(window));
        let len = editor.fields.len();
        let next = current.map_or(0, |index| (index + if forward { 1 } else { len - 1 }) % len);
        compat::focus(window, &self.form_inputs[next].focus_handle(cx), cx);
        true
    }

    pub(crate) fn close_window_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self.local.window_config.editor.as_mut() else {
            return false;
        };
        if editor.recording {
            editor.recording = false;
        } else {
            self.local.window_config.editor = None;
            self.focus_feature_search(window, cx);
        }
        cx.notify();
        true
    }

    pub(crate) fn record_window_chord(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.local.window_config.editor.as_mut() else {
            return;
        };
        if let EditorKind::Grid(_, _, grid) = &mut editor.kind {
            let [dx, dy] = match event.keystroke.key.as_str() {
                "left" => [-1, 0],
                "right" => [1, 0],
                "up" => [0, -1],
                "down" => [0, 1],
                _ => return,
            };
            cx.stop_propagation();
            grid.cursor = [
                (i32::from(grid.cursor[0]) + dx).clamp(0, 5) as u8,
                (i32::from(grid.cursor[1]) + dy).clamp(0, 3) as u8,
            ];
            if !event.keystroke.modifiers.shift {
                grid.anchor = grid.cursor;
            }
            grid.extending = false;
            let value = percent_text(grid.region().edges());
            self.form_inputs[0].update(cx, |input, cx| input.set_value(&value, window, cx));
            return;
        }
        if !editor.recording {
            let modifiers = event.keystroke.modifiers;
            if !(modifiers.alt && !modifiers.control && !modifiers.shift && !modifiers.platform) {
                return;
            }
            let key = event.keystroke.key.as_str();
            if let Ok(number) = key.parse::<usize>()
                && (1..=editor.toggles.len()).contains(&number)
            {
                editor.toggle(number - 1);
            } else if let Some(index) = hotkey_field(editor)
                && matches!(key, "r" | "backspace")
            {
                if key == "r" {
                    editor.recording = true;
                    compat::focus(window, &self.form_inputs[index].focus_handle(cx), cx);
                } else {
                    self.form_inputs[index].update(cx, |input, cx| input.clear(window, cx));
                }
            } else if matches!(editor.kind, EditorKind::Layout(..)) {
                let selected = editor.selected;
                match key {
                    "up" => self.select_layout_row(selected.saturating_sub(1), window, cx),
                    "down" => self.select_layout_row(selected + 1, window, cx),
                    "a" => self.add_layout_windows(window, cx),
                    "delete" => self.remove_layout_row(window, cx),
                    _ => return,
                }
            } else {
                return;
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        cx.stop_propagation();
        let stroke = &event.keystroke;
        if stroke.key == "escape" {
            editor.recording = false;
            cx.notify();
            return;
        }
        let mut parts = Vec::new();
        let mods = stroke.modifiers;
        if mods.control {
            parts.push("Ctrl");
        }
        if mods.alt {
            parts.push("Alt");
        }
        if mods.shift {
            parts.push("Shift");
        }
        if mods.platform {
            parts.push("Win");
        }
        let key = match stroke.key.as_str() {
            "left" => "Left",
            "right" => "Right",
            "up" => "Up",
            "down" => "Down",
            other => other,
        };
        parts.push(key);
        if let Ok(chord) = ShortcutChord::parse(&parts.join("+")) {
            editor.recording = false;
            if let Some(index) = hotkey_field(editor) {
                self.form_inputs[index].update(cx, |input, cx| {
                    input.set_value(&chord.canonical(), window, cx)
                });
            }
        }
        cx.notify();
    }

    pub(crate) fn save_window_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self.local.window_config.editor.as_ref() else {
            return false;
        };
        if editor.recording {
            return true;
        }
        let operation = match &editor.kind {
            EditorKind::Exact(target, resize, _) => {
                Some((target.clone(), exact_operation(editor, *resize)))
            }
            EditorKind::Grid(target, work, _) => Some((
                target.clone(),
                parse_region(editor.fields[0].1.trim()).map(|region| {
                    management::Operation::TileOnDisplay {
                        region,
                        work: *work,
                        maximize: false,
                    }
                }),
            )),
            _ => None,
        };
        if let Some((target, result)) = operation {
            match result {
                Ok(operation) => {
                    self.close_window_editor(window, cx);
                    self.run_window_operation(Some(target), operation, window, cx);
                }
                Err(error) => {
                    if let Some(editor) = self.local.window_config.editor.as_mut() {
                        editor.error = Some(error);
                    }
                }
            }
            cx.notify();
            return true;
        }
        let result = window_settings_from_editor(&self.local.window_config.settings, editor)
            .and_then(|next| self.commit_window_settings(next));
        match result {
            Ok(()) => {
                self.close_window_editor(window, cx);
                self.update_window_catalog();
                self.notify_collection("Window settings saved.".into(), cx);
            }
            Err(error) => {
                if let Some(editor) = self.local.window_config.editor.as_mut() {
                    editor.error = Some(error);
                }
            }
        }
        cx.notify();
        true
    }

    fn commit_window_settings(&mut self, next: WindowSettings) -> Result<(), String> {
        let config = &mut self.local.window_config;
        if !self.smoke_fixture {
            let driver = self
                .driver
                .as_ref()
                .ok_or_else(|| "Window settings storage is unavailable".to_owned())?;
            let staged = config.prepare_hotkeys(&next)?;
            let revision = next.save(driver, config.revision)?;
            config.revision = Some(revision);
            config.install(next, staged);
        } else {
            config.settings = next;
        }
        self.rebuild_feature_providers();
        self.resync_search();
        Ok(())
    }

    fn delete_window_definition(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.local.window_config.editor.as_ref() else {
            return;
        };
        let id = match &editor.kind {
            EditorKind::Preset(Some(id)) | EditorKind::Layout(Some(id), _) => id.clone(),
            _ => return,
        };
        let mut next = self.local.window_config.settings.clone();
        next.presets.remove(&id);
        next.layouts.remove(&id);
        next.commands.remove(&id);
        match self.commit_window_settings(next) {
            Ok(()) => {
                self.close_window_editor(window, cx);
                self.update_window_catalog();
            }
            Err(error) => self.notify_collection(error, cx),
        }
    }

    fn select_grid_cell(&mut self, cell: [u8; 2], window: &mut Window, cx: &mut Context<Self>) {
        let Some(EditorKind::Grid(_, _, grid)) = self
            .local
            .window_config
            .editor
            .as_mut()
            .map(|editor| &mut editor.kind)
        else {
            return;
        };
        grid.cursor = cell;
        if !grid.extending {
            grid.anchor = cell;
        }
        grid.extending = !grid.extending;
        let value = percent_text(grid.region().edges());
        self.form_inputs[0].update(cx, |input, cx| input.set_value(&value, window, cx));
        compat::focus(window, &self.form_inputs[0].focus_handle(cx), cx);
        cx.notify();
    }
}

fn exact_operation(editor: &Editor, resize: bool) -> Result<management::Operation, String> {
    let parse = |index: usize| {
        editor.fields[index]
            .1
            .trim()
            .parse::<i32>()
            .map_err(|_| "Enter whole pixel values".to_owned())
    };
    let (a, b) = (parse(0)?, parse(1)?);
    if resize {
        if !(1..=32767).contains(&a) || !(1..=32767).contains(&b) {
            return Err("Enter positive dimensions of up to 32767 pixels".into());
        }
        Ok(management::Operation::Resize {
            width: a as u32,
            height: b as u32,
        })
    } else {
        Ok(management::Operation::Position { x: a, y: b })
    }
}

fn hotkey_field(editor: &Editor) -> Option<usize> {
    editor
        .fields
        .iter()
        .position(|(label, _)| *label == "Global shortcut")
}

fn command_preferences(
    alias: &str,
    hotkey: &str,
    enabled: bool,
    favorite: bool,
) -> Result<CommandPreferences, String> {
    let alias = alias.trim();
    if alias.chars().count() > 48 || alias.chars().any(char::is_control) {
        return Err("Use a search alias of 48 characters or fewer".into());
    }
    let hotkey = if hotkey.trim().is_empty() {
        String::new()
    } else {
        ShortcutChord::parse(hotkey)
            .map_err(|error| error.to_string())?
            .canonical()
    };
    Ok(CommandPreferences {
        alias: alias.into(),
        hotkey,
        disabled: !enabled,
        favorite,
    })
}

fn layout_fields(entry: Option<&LayoutWindow>) -> [(&'static str, String); 4] {
    [
        (
            "Window title match (blank = any)",
            entry.map_or_else(String::new, |entry| entry.title.clone()),
        ),
        (
            "X, Y, width, height (%)",
            entry.map_or_else(String::new, |entry| percent_text(entry.edges)),
        ),
        (
            "Display work area (x, y, w, h)",
            entry.map_or_else(String::new, |entry| {
                format!(
                    "{}, {}, {}, {}",
                    entry.display[0], entry.display[1], entry.display[2], entry.display[3]
                )
            }),
        ),
        (
            "Launch executable if missing (optional)",
            entry
                .and_then(|entry| entry.launch.clone())
                .unwrap_or_default(),
        ),
    ]
}

fn preset_geometry(preset: &CustomCommand) -> String {
    if let Some(input) = &preset.input {
        return input.clone();
    }
    preset.pixels.map_or_else(
        || percent_text(preset.edges),
        |[x, y, w, h]| format!("{x}, {y}, {w}, {h} px"),
    )
}

fn rect_text([x, y, w, h]: [i32; 4]) -> String {
    format!("{x}, {y}, {w}, {h}")
}

fn percent_text([l, t, r, b]: [u8; 4]) -> String {
    let percent = |value: u8| f32::from(value) * 100. / 120.;
    format!(
        "{:.2}, {:.2}, {:.2}, {:.2}",
        percent(l),
        percent(t),
        percent(r.saturating_sub(l)),
        percent(b.saturating_sub(t))
    )
}

fn parse_region(text: &str) -> Result<Region, String> {
    region_from_percent(percent_values(text)?)
}

fn percent_values(text: &str) -> Result<[f64; 4], String> {
    let values: Vec<f64> = text
        .split(',')
        .map(|value| value.trim().trim_end_matches('%').parse())
        .collect::<Result<_, _>>()
        .map_err(|_| "Enter four comma-separated numbers")?;
    values
        .try_into()
        .map_err(|_| "Enter X, Y, width and height".into())
}

fn region_from_percent(values: [f64; 4]) -> Result<Region, String> {
    let [x, y, w, h] = values;
    if !values
        .iter()
        .all(|v| v.is_finite() && *v >= 0. && *v <= 100.)
        || x + w > 100.01
        || y + h > 100.01
    {
        return Err("The rectangle must fit within the display (0–100%)".into());
    }
    let edge = |value: f64| (value * 1.2).round() as u8;
    Region::from_edges([edge(x), edge(y), edge(x + w), edge(y + h)])
        .ok_or_else(|| "Width and height must be greater than zero".into())
}

fn integers(text: &str) -> Result<[i32; 4], String> {
    text.split(',')
        .map(|value| value.trim().parse())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Enter four comma-separated integers".to_owned())?
        .try_into()
        .map_err(|_| "Enter four comma-separated integers".into())
}

fn parse_preset(text: &str, anchor: &str) -> Result<PresetGeometry, String> {
    let alignment = management::alignment(anchor).ok_or_else(|| {
        "Choose a valid anchor such as Top Left, Center or Bottom Right".to_owned()
    })?;
    if let Some(text) = text.strip_suffix("px") {
        let rect @ [x, y, w, h] = integers(text)?;
        if x.unsigned_abs() > 32767
            || y.unsigned_abs() > 32767
            || !(1..=32767).contains(&w)
            || !(1..=32767).contains(&h)
        {
            return Err("Use offsets and positive pixel dimensions within 32767 pixels".into());
        }
        Ok(PresetGeometry::Pixels {
            rect,
            anchor: alignment,
        })
    } else {
        let values = percent_values(text)?;
        let [x, y, w, h] = values;
        let left = (100. - w) * alignment[0].fraction() + x;
        let top = (100. - h) * alignment[1].fraction() + y;
        region_from_percent([left, top, w, h]).map(PresetGeometry::Region)
    }
}

fn parse_display(text: &str) -> Result<Option<WorkArea>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let [x, y, w, h] = integers(text)?;
    if w < 1 || h < 1 {
        return Err("The display work area must have positive dimensions".into());
    }
    Ok(Some(WorkArea::new(x, y, w as u32, h as u32)))
}

fn window_settings_from_editor(
    current: &WindowSettings,
    editor: &Editor,
) -> Result<WindowSettings, String> {
    let mut next = current.clone();
    let value = |i: usize| editor.fields[i].1.trim();
    let enabled = editor.toggles[0].1;
    if matches!(editor.kind, EditorKind::Settings) {
        for (i, gap) in next.gaps.iter_mut().enumerate() {
            *gap = value(i)
                .parse::<u16>()
                .ok()
                .filter(|gap| *gap <= 120)
                .ok_or_else(|| "Use gap values between 0 and 120 pixels".to_owned())?;
        }
        next.gaps_enabled = enabled;
        next.cycle_fractions = editor.toggles[1].1;
        next.cycle_displays = editor.toggles[2].1;
        next.scale_on_display = editor.toggles[3].1;
        let pair = |index: usize, lower: u16, upper: u16| -> Result<[u16; 2], String> {
            let (a, b) = value(index)
                .split_once(',')
                .ok_or_else(|| "Enter two comma-separated values".to_owned())?;
            let parse = |text: &str| {
                text.trim()
                    .parse::<u16>()
                    .ok()
                    .filter(|v| (lower..=upper).contains(v))
                    .ok_or_else(|| format!("Enter values between {lower} and {upper}"))
            };
            Ok([parse(a)?, parse(b)?])
        };
        next.almost_maximize = Some(pair(4, 1, 100)?.map(|v| v as u8));
        next.reasonable_size = Some(pair(5, 1, 100)?.map(|v| v as u8));
        let [resize, movement] = pair(6, 0, 400)?;
        if resize == 0 {
            return Err("Resize step must be greater than zero".into());
        }
        next.resize_increment = Some(resize);
        next.movement_increment = movement;
        return Ok(next);
    }
    if let EditorKind::Command(id) = &editor.kind {
        let favorite = next.commands.get(id).is_some_and(|entry| entry.favorite);
        next.commands.insert(
            id.clone(),
            command_preferences(value(0), value(1), enabled, favorite)?,
        );
        return Ok(next);
    }
    let name = value(0);
    if name.is_empty() || name.chars().count() > 80 {
        return Err("Enter a name of 1–80 characters".into());
    }
    let id = match &editor.kind {
        EditorKind::Preset(id) => {
            let id = id.clone().unwrap_or_else(|| next.allocate_id("custom"));
            let geometry = parse_preset(value(3), value(4))?;
            let display = parse_display(value(5))?;
            if let Some(work) = display
                && !management::displays()
                    .map_err(|error| error.to_string())?
                    .iter()
                    .any(|display| display.work == work)
            {
                return Err("That display work area is not currently connected".into());
            }
            let use_gaps = editor.toggles[1].1;
            let operation = management::Operation::Preset {
                geometry,
                display,
                use_gaps,
            };
            next.presets.insert(
                id.clone(),
                CustomCommand {
                    name: name.into(),
                    edges: operation.preview().expect("presets have geometry").edges(),
                    pixels: match geometry {
                        PresetGeometry::Pixels { rect, .. } => Some(rect),
                        _ => None,
                    },
                    input: Some(value(3).into()),
                    anchor: value(4).into(),
                    display: display
                        .map(|work| [work.x, work.y, work.width as i32, work.height as i32]),
                    ignore_gaps: !use_gaps,
                },
            );
            id
        }
        EditorKind::Layout(id, entries) => {
            let id = id.clone().unwrap_or_else(|| next.allocate_id("layout"));
            let mut entries = entries.clone();
            update_layout_entry(&mut entries, editor)?;
            if entries.is_empty() {
                return Err("A layout needs at least one window".into());
            }
            next.layouts.insert(
                id.clone(),
                SavedLayout {
                    name: name.into(),
                    windows: entries,
                },
            );
            id
        }
        _ => unreachable!(),
    };
    let favorite = next.commands.get(&id).is_some_and(|entry| entry.favorite);
    next.commands.insert(
        id,
        command_preferences(value(1), value(2), enabled, favorite)?,
    );
    Ok(next)
}

fn update_layout_entry(entries: &mut [LayoutWindow], editor: &Editor) -> Result<(), String> {
    let Some(entry) = entries.get_mut(editor.selected) else {
        return Ok(());
    };
    entry.title = editor.fields[3].1.trim().to_owned();
    entry.edges = parse_region(&editor.fields[4].1)?.edges();
    let display = integers(&editor.fields[5].1)?;
    if display[2] <= 0 || display[3] <= 0 {
        return Err("Display dimensions must be positive".into());
    }
    entry.display = display;
    let launch = editor.fields[6].1.trim();
    if !launch.is_empty() {
        let path = std::path::Path::new(launch);
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
        {
            return Err("Enter an absolute .exe path or leave launch blank".into());
        }
    }
    entry.launch = (!launch.is_empty()).then(|| launch.to_owned());
    Ok(())
}

impl Launcher {
    pub(crate) fn duplicate_window_command(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &self.local.window_config.settings;
        let (title, geometry, anchor, display, gaps) =
            if let Some(preset) = settings.presets.get(id) {
                (
                    preset.name.clone(),
                    preset_geometry(preset),
                    preset.anchor.clone(),
                    preset.display.map(rect_text).unwrap_or_default(),
                    !preset.ignore_gaps,
                )
            } else {
                let Some(definition) = management::command(id) else {
                    return;
                };
                let management::Operation::Tile(region) =
                    settings.operation(id).unwrap_or(definition.operation)
                else {
                    return;
                };
                (
                    definition.title.into(),
                    percent_text(region.edges()),
                    String::new(),
                    String::new(),
                    true,
                )
            };
        self.open_window_editor(EditorKind::Preset(None), window, cx);
        if let Some(editor) = self.local.window_config.editor.as_mut() {
            editor.fields[0].1 = format!("{title} Copy");
            editor.fields[3].1 = geometry;
            editor.fields[4].1 = anchor;
            editor.fields[5].1 = display;
            editor.toggles[1].1 = gaps;
        }
        self.populate_window_fields(window, cx);
    }

    fn select_layout_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.local.window_config.editor.as_mut() else {
            return;
        };
        let EditorKind::Layout(_, entries) = &editor.kind else {
            return;
        };
        if index == editor.selected || index >= entries.len() {
            return;
        }
        let mut updated = entries.clone();
        if let Err(error) = update_layout_entry(&mut updated, editor) {
            editor.error = Some(error);
        } else if let EditorKind::Layout(_, entries) = &mut editor.kind {
            *entries = updated;
            editor.selected = index;
            editor.fields[3..7].clone_from_slice(&layout_fields(entries.get(index)));
            self.populate_window_fields(window, cx);
        }
        cx.notify();
    }

    fn remove_layout_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.local.window_config.editor.as_mut() else {
            return;
        };
        let EditorKind::Layout(_, entries) = &mut editor.kind else {
            return;
        };
        if editor.selected >= entries.len() {
            return;
        }
        entries.remove(editor.selected);
        editor.selected = editor.selected.min(entries.len().saturating_sub(1));
        editor.fields[3..7].clone_from_slice(&layout_fields(entries.get(editor.selected)));
        self.populate_window_fields(window, cx);
        cx.notify();
    }

    fn add_layout_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let version = self.local.window_config.editor_version;
        let task = cx
            .background_executor()
            .spawn(async { window_settings::capture_layout() });
        cx.spawn_in(window, async move |this, cx| {
            let capture = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.local.window_config.editor_version != version {
                    return;
                }
                let Some(editor) = this.local.window_config.editor.as_mut() else {
                    return;
                };
                let EditorKind::Layout(_, entries) = &editor.kind else {
                    return;
                };
                let mut merged = entries.clone();
                if let Err(error) = update_layout_entry(&mut merged, editor) {
                    editor.error = Some(error);
                    cx.notify();
                    return;
                }
                match capture {
                    Ok(candidates) => {
                        for entry in candidates {
                            if merged.len() == 32 {
                                break;
                            }
                            if !merged
                                .iter()
                                .any(|old| old.app == entry.app && old.title == entry.title)
                            {
                                merged.push(entry);
                            }
                        }
                    }
                    Err(error) => {
                        editor.error = Some(error);
                        cx.notify();
                        return;
                    }
                }
                if let EditorKind::Layout(_, entries) = &mut editor.kind {
                    *entries = merged;
                    editor.fields[3..7]
                        .clone_from_slice(&layout_fields(entries.get(editor.selected)));
                    this.populate_window_fields(window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

pub(crate) fn render(
    launcher: &Launcher,
    editor: &Editor,
    palette: Palette,
    window: &mut Window,
    cx: &mut Context<Launcher>,
) -> gpui::Stateful<Div> {
    let shortcut = hotkey_field(editor);
    let deleting = matches!(
        editor.kind,
        EditorKind::Preset(Some(_)) | EditorKind::Layout(Some(_), _)
    );
    let form = div()
        .id("window-editor-fields")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_2()
        .px_3()
        .py_2()
        .children(editor.fields.iter().enumerate().map(|(index, (label, _))| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(palette.subtle).child(*label))
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .border_1()
                                .border_color(palette.line)
                                .rounded(px(6.))
                                .px_2()
                                .py_1()
                                .child(launcher.form_inputs[index].clone()),
                        )
                        .when(shortcut == Some(index), |el| {
                            el.child(
                                button(
                                    "record-window-hotkey",
                                    if editor.recording {
                                        "Press keys…"
                                    } else {
                                        "Record"
                                    },
                                    palette,
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        if let Some(editor) =
                                            this.local.window_config.editor.as_mut()
                                        {
                                            editor.recording = !editor.recording;
                                            compat::focus(
                                                window,
                                                &this.form_inputs[index].focus_handle(cx),
                                                cx,
                                            );
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                button("clear-window-hotkey", "Clear", palette).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.form_inputs[index]
                                            .update(cx, |input, cx| input.clear(window, cx));
                                    }),
                                ),
                            )
                        }),
                )
        }))
        .children(
            editor
                .toggles
                .iter()
                .enumerate()
                .map(|(index, (label, enabled))| {
                    button(
                        ("window-editor-toggle", index),
                        format!(
                            "{}  {label} · Alt+{}",
                            if *enabled { "✓" } else { "○" },
                            index + 1
                        ),
                        palette,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.local.window_config.editor.as_mut() {
                            editor.toggle(index);
                            cx.notify();
                        }
                    }))
                }),
        );
    let preview = match &editor.kind {
        EditorKind::Preset(_) => {
            let geometry = parse_preset(editor.fields[3].1.trim(), &editor.fields[4].1).ok();
            let work = parse_display(&editor.fields[5].1).ok().flatten().unwrap_or(WorkArea::new(0, 0, 1920, 1080));
            let region = geometry.map(|geometry| {
                let gaps = if editor.toggles[1].1 { launcher.local.window_config.settings.gaps() } else { Default::default() };
                Region::capture(geometry.bounds(work, gaps), work)
            });
            div().flex().flex_col().items_center().justify_center().gap_2().size_full()
                .when_some(region, |el, region| el.child(visual::window_layout_tile(region, 156., palette)))
                .child(div().text_xs().text_color(palette.subtle).child(format!("Work area · {} × {}", work.width, work.height)))
                .when(editor.displays.len() > 1, |el| {
                    el.child(button("preset-target-display", "Target’s display", palette)
                        .on_click(cx.listener(|this, _, window, cx| this.form_inputs[5].update(cx, |input, cx| input.clear(window, cx)))))
                        .children(editor.displays.iter().enumerate().map(|(index, monitor)| {
                            let work = monitor.work;
                            let value = rect_text([work.x, work.y, work.width as i32, work.height as i32]);
                            button(("preset-display", index), format!("Display {} · {} × {}", index + 1, monitor.resolution.0, monitor.resolution.1), palette)
                                .on_click(cx.listener(move |this, _, window, cx| this.form_inputs[5].update(cx, |input, cx| input.set_value(&value, window, cx))))
                        }))
                })
        }
        EditorKind::Layout(_, entries) => {
            div().size_full().child(div().id("window-layout-entry-list").size_full().overflow_y_scroll().flex().flex_col().gap_1()
                .children(layout_monitors(entries, editor, palette))
                .children(entries.iter().enumerate().map(|(index, entry)| {
                    let region = if index == editor.selected {
                        parse_region(editor.fields[4].1.trim()).ok()
                    } else {
                        Region::from_edges(entry.edges)
                    };
                    div().id(("edit-layout-window", index)).flex().items_center().gap_2().px_1().py_1()
                        .rounded(px(6.)).cursor_pointer()
                        .when(index == editor.selected, |el| el.bg(palette.theme.surface_raised))
                        .hover(|el| el.bg(palette.theme.surface_raised))
                        .on_click(cx.listener(move |this, _, window, cx| this.select_layout_row(index, window, cx)))
                        .child(if entry.artwork.is_some() {
                            visual::command_tile(Icon::Windows, entry.artwork.as_deref(), &launcher.data_dir.join("icons"), 24., palette, window, cx)
                        } else if let Some(region) = region {
                            visual::window_layout_tile(region, 24., palette)
                        } else {
                            visual::tile(Icon::Windows, 24., palette)
                        })
                        .child(div().w(px(104.)).truncate().text_xs().child(if entry.title.is_empty() { entry.app.clone() } else { entry.title.clone() }))
                }))
                .child(button("add-layout-windows", "Add open windows", palette)
                    .on_click(cx.listener(|this, _, window, cx| this.add_layout_windows(window, cx))))
                .when(!entries.is_empty(), |el| el.child(button("remove-layout-window", "Remove selected", palette)
                    .on_click(cx.listener(|this, _, window, cx| this.remove_layout_row(window, cx))))))
        }
        EditorKind::Settings => {
            div().flex().flex_col().gap_2().child(visual::tile(Icon::Settings, 42., palette))
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Window Management"))
                .child(div().text_xs().text_color(palette.subtle).child("Gaps apply to work-area layouts. Native Maximize still uses Windows’ own placement."))
                .child(button("restore-window-defaults", "Reset gaps and cycling", palette)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(editor) = this.local.window_config.editor.as_mut() {
                            for ((_, value), default) in editor.fields.iter_mut().zip(["0", "0", "0", "0", "90, 90", "70, 70", "80, 0"]) {
                                *value = default.into();
                            }
                            for (_, toggle) in &mut editor.toggles { *toggle = false; }
                            this.populate_window_fields(window, cx);
                            cx.notify();
                        }
                    })))
        }
        EditorKind::Command(id) => {
            div().flex().flex_col().items_center().justify_center().gap_3().size_full()
                .when_some(management::command(id).and_then(|definition| definition.operation.preview()), |el, region| {
                    el.child(visual::window_layout_tile(region, 136., palette))
                })
                .child(div().text_xs().text_color(palette.subtle).child("Shortcut and search preferences"))
        }
        EditorKind::Exact(_, resize, _) => {
            div().flex().flex_col().gap_2()
                .child(visual::tile(Icon::WindowMove, 42., palette))
                .child(div().text_xs().text_color(palette.subtle).child(if *resize {
                    "Enter the visible width and height. Apps can enforce a minimum size."
                } else {
                    "Offsets are relative to the display work area. Window size is preserved."
                }))
        }
        EditorKind::Grid(..) => {
            let active = parse_region(editor.fields[0].1.trim()).ok().map(Region::edges);
            div().flex().flex_col().gap_2()
                .child(div().flex().flex_col().gap_1().children((0..4u8).map(|y| {
                    div().flex().gap_1().children((0..6u8).map(|x| {
                        let selected = active.is_some_and(|[l, t, r, b]| x * 20 >= l && (x + 1) * 20 <= r && y * 30 >= t && (y + 1) * 30 <= b);
                        div().id(("grid-cell", usize::from(y * 6 + x)))
                            .size(px(20.)).rounded(px(3.)).border_1().border_color(palette.line)
                            .bg(if selected { palette.accent_text.opacity(0.55) } else { palette.theme.surface })
                            .hover(|el| el.border_color(palette.accent_text))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| this.select_grid_cell([x, y], window, cx)))
                    }).collect::<Vec<_>>())
                }).collect::<Vec<_>>()))
                .child(div().text_xs().text_color(palette.subtle).child("Click two corners or use arrows; hold Shift to extend. Enter applies."))
        }
    };
    div()
        .id("window-editor")
        .size_full()
        .flex()
        .flex_col()
        .bg(palette.theme.background)
        .capture_key_down(
            cx.listener(|this, event, window, cx| this.record_window_chord(event, window, cx)),
        )
        .child(
            div()
                .px_4()
                .py_2()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(editor.title.clone()),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(
                    div()
                        .w(px(180.))
                        .flex_none()
                        .border_r_1()
                        .border_color(palette.line)
                        .p_3()
                        .child(preview),
                )
                .child(form),
        )
        .when_some(editor.error.as_ref(), |el, error| {
            el.child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(palette.theme.danger)
                    .child(error.clone()),
            )
        })
        .child(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(palette.line)
                .when(deleting, |el| {
                    el.child(
                        button("delete-window-definition", "Delete", palette).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.delete_window_definition(window, cx)
                            }),
                        ),
                    )
                })
                .child(
                    button("cancel-window-editor", "Cancel", palette).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.close_window_editor(window, cx);
                        },
                    )),
                )
                .child(
                    button("save-window-editor", editor.primary(), palette).on_click(cx.listener(
                        |this, _, window, cx| {
                            this.save_window_editor(window, cx);
                        },
                    )),
                ),
        )
}

fn layout_monitors(entries: &[LayoutWindow], editor: &Editor, palette: Palette) -> Vec<Div> {
    let mut displays = BTreeMap::<_, Vec<_>>::new();
    for (index, entry) in entries.iter().enumerate() {
        let editing = editor.selected == index;
        let display = if editing {
            integers(&editor.fields[5].1).unwrap_or(entry.display)
        } else {
            entry.display
        };
        let region = if editing {
            parse_region(&editor.fields[4].1).ok()
        } else {
            Region::from_edges(entry.edges)
        };
        if let Some(region) = region {
            displays.entry(display).or_default().push((region, editing));
        }
    }
    displays
        .into_iter()
        .enumerate()
        .map(|(index, ([_, _, width, height], mut entries))| {
            let scale = (146. / width.max(1) as f32).min(84. / height.max(1) as f32);
            let (w, h) = (width.max(1) as f32 * scale, height.max(1) as f32 * scale);
            entries.sort_by_key(|(_, editing)| *editing);
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .mb_1()
                .child(
                    div()
                        .relative()
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(palette.line)
                        .overflow_hidden()
                        .children(entries.into_iter().map(|(region, editing)| {
                            let [x, y, width, height] = region.normalized();
                            div()
                                .absolute()
                                .left(px(x * w))
                                .top(px(y * h))
                                .w(px(width * w))
                                .h(px(height * h))
                                .bg(palette
                                    .accent_text
                                    .opacity(if editing { 0.58 } else { 0.22 }))
                                .border_1()
                                .border_color(palette.accent_text.opacity(if editing {
                                    0.9
                                } else {
                                    0.48
                                }))
                        })),
                )
                .child(div().text_xs().text_color(palette.subtle).child(format!(
                    "Display {} · {} × {}",
                    index + 1,
                    width,
                    height
                )))
        })
        .collect()
}

fn button(
    id: impl Into<gpui::ElementId>,
    title: impl Into<SharedString>,
    palette: Palette,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .px_2()
        .py_1()
        .rounded(px(5.))
        .border_1()
        .border_color(palette.line)
        .text_xs()
        .cursor_pointer()
        .hover(|el| el.bg(palette.theme.surface_raised))
        .child(title.into())
}
