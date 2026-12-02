//! Window search provider and command construction.
//!
//! Window identities are snapshot-scoped: rebuild the provider after a refresh
//! or after an action reports `NotFound`. Query never enumerates windows itself.

use ansa_domain::{Command, CommandId, CommandKind};
use ansa_platform_api::window::{WindowInfo, WindowState};

use crate::feature_provider::FeatureCommandProvider;
use crate::window_settings::WindowSettings;

/// Stable provider name.
pub const WINDOW_PROVIDER_NAME: &str = "windows";
/// Provider priority after scripts and before the catalog.
pub const WINDOW_PROVIDER_PRIORITY: i32 = -10;
/// Command that opens the window manager.
pub const WINDOW_MANAGE_COMMAND_ID: &str = "window:manage";
pub const WINDOW_CATALOG_COMMAND_ID: &str = "window:catalog";
/// Maximum title/application characters used in commands.
const MAX_LABEL_CHARS: usize = 96;

fn bounded(value: &str, limit: usize) -> String {
    let mut value: String = value.chars().take(limit).collect();
    if value.chars().count() == limit {
        value.push('…');
    }
    value
}

fn state_label(state: WindowState) -> &'static str {
    match state {
        WindowState::Normal => "normal",
        WindowState::Minimized => "minimized",
        WindowState::Maximized => "maximized",
        WindowState::Fullscreen => "fullscreen",
    }
}

/// Builds the command snapshot for a window enumeration.
pub fn window_commands(windows: &[WindowInfo]) -> Vec<Command> {
    let count = windows.len();
    let manage = Command::new(
        CommandId::parse(WINDOW_MANAGE_COMMAND_ID).expect("static window command id"),
        "Switch Windows",
        CommandKind::Feature {
            namespace: "window".into(),
        },
    )
    .with_search_role(ansa_domain::SearchRole::WindowManagement)
    .with_subtitle(if count == 0 {
        "Find and focus an open application window".to_owned()
    } else {
        format!("{count} open window{}", if count == 1 { "" } else { "s" })
    })
    .with_keywords(["window", "windows", "focus", "switch windows"]);

    let mut commands = vec![manage];
    for window in windows {
        let Ok(id) = CommandId::from_parts("window", window.id.to_string()) else {
            continue;
        };
        let display = window
            .display
            .map(|display| format!(" · display {}", display + 1))
            .unwrap_or_default();
        commands.push(
            Command::new(
                id,
                bounded(&window.title, MAX_LABEL_CHARS),
                CommandKind::Feature {
                    namespace: "window".into(),
                },
            )
            .with_search_role(ansa_domain::SearchRole::OpenWindow)
            .with_subtitle(format!(
                "{}{} · {}{}",
                bounded(&window.app, 48),
                if window.focused { " · focused" } else { "" },
                state_label(window.state),
                display
            ))
            .with_keywords(["focus"]),
        );
    }
    commands
}

/// Root commands for the checked Windows window-management service.
pub fn management_commands() -> Vec<Command> {
    if !cfg!(windows) {
        return Vec::new();
    }
    std::iter::once(management_catalog_command())
        .chain(builtin_management_commands(|definition| {
            !ansa_platform_api::window::management::UNIX_COMMANDS
                .iter()
                .any(|unix| unix.id == definition.id)
        }))
        .collect()
}

fn management_catalog_command() -> Command {
    Command::new(
        CommandId::parse(WINDOW_CATALOG_COMMAND_ID).expect("static window catalog id"),
        "Window Management",
        CommandKind::Feature {
            namespace: "window".into(),
        },
    )
    .with_search_role(ansa_domain::SearchRole::WindowManagement)
    .with_subtitle("Browse positioning, window state, and display commands")
    .with_keywords(["window layout", "window commands"])
}

fn builtin_management_commands(
    enabled: impl Fn(&ansa_platform_api::window::management::Definition) -> bool,
) -> impl Iterator<Item = Command> {
    ansa_platform_api::window::management::COMMANDS
        .iter()
        .chain(ansa_platform_api::window::management::UNIX_COMMANDS)
        .filter(move |definition| enabled(definition))
        .map(|definition| {
            Command::new(
                CommandId::from_parts("window", definition.id).expect("static window command id"),
                definition.title,
                CommandKind::Feature {
                    namespace: "window".into(),
                },
            )
            .with_search_role(ansa_domain::SearchRole::WindowManagement)
            .with_subtitle(definition.family)
            .with_keywords([definition.alias, definition.family])
        })
}

/// Publish only the management operations supported by the probed desktop.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn unix_window_provider(
    windows: &[WindowInfo],
    ids: &[&str],
    settings: &WindowSettings,
) -> FeatureCommandProvider {
    let mut commands = window_commands(windows);
    if !ids.is_empty() {
        commands.push(management_catalog_command());
        commands.extend(builtin_management_commands(|definition| {
            ids.contains(&definition.id) && settings.operation(definition.id).is_some()
        }));
        if let Ok(id) = CommandId::from_parts("window", "settings") {
            commands.push(
                Command::new(
                    id,
                    "Window Management Settings",
                    CommandKind::Feature {
                        namespace: "window".into(),
                    },
                )
                .with_search_role(ansa_domain::SearchRole::WindowManagement)
                .with_subtitle("Gaps, cycling and saved layouts"),
            );
        }
        for (id, title) in [
            ("switch-workspace", "Switch to Workspace"),
            ("switch-next-workspace", "Next Workspace"),
            ("switch-previous-workspace", "Previous Workspace"),
            ("move-to-workspace", "Move Window to Workspace"),
        ] {
            if ids.contains(&id)
                && let Ok(id) = CommandId::from_parts("window", id)
            {
                commands.push(
                    Command::new(
                        id,
                        title,
                        CommandKind::Feature {
                            namespace: "window".into(),
                        },
                    )
                    .with_search_role(ansa_domain::SearchRole::WindowManagement)
                    .with_subtitle("Workspace Management"),
                );
            }
        }
        for (id, preset) in &settings.presets {
            if settings.operation(id).is_some()
                && let Ok(id) = CommandId::from_parts("window", id)
            {
                commands.push(
                    Command::new(
                        id,
                        &preset.name,
                        CommandKind::Feature {
                            namespace: "window".into(),
                        },
                    )
                    .with_search_role(ansa_domain::SearchRole::WindowManagement)
                    .with_subtitle("Custom window command"),
                );
            }
        }
        if ids.contains(&"left-half") {
            for (id, title) in std::iter::once(("capture-layout", "Save Current Window Layout"))
                .chain(settings.layouts.iter().filter_map(|(id, layout)| {
                    (!settings
                        .commands
                        .get(id)
                        .is_some_and(|entry| entry.disabled))
                    .then_some((id.as_str(), layout.name.as_str()))
                }))
            {
                if let Ok(id) = CommandId::from_parts("window", id) {
                    commands.push(
                        Command::new(
                            id,
                            title,
                            CommandKind::Feature {
                                namespace: "window".into(),
                            },
                        )
                        .with_search_role(ansa_domain::SearchRole::WindowManagement)
                        .with_subtitle("Saved Window Layouts"),
                    );
                }
            }
        }
        for command in &mut commands {
            if let Some(prefs) = settings.commands.get(command.id.local()) {
                command.alias = (!prefs.alias.is_empty()).then(|| prefs.alias.clone());
            }
        }
    }
    FeatureCommandProvider::new(WINDOW_PROVIDER_NAME, WINDOW_PROVIDER_PRIORITY, commands)
}

/// Builds the registered provider for a window snapshot.
pub fn window_provider(windows: &[WindowInfo]) -> FeatureCommandProvider {
    configured_window_provider(windows, &WindowSettings::default())
}

pub fn configured_window_provider(
    windows: &[WindowInfo],
    settings: &WindowSettings,
) -> FeatureCommandProvider {
    let mut commands = window_commands(windows);
    if cfg!(windows) {
        let kind = || CommandKind::Feature {
            namespace: "window".into(),
        };
        let make = |id, name: &str, subtitle: &str| {
            CommandId::from_parts("window", id).ok().map(|id| {
                Command::new(id, name, kind())
                    .with_search_role(ansa_domain::SearchRole::WindowManagement)
                    .with_subtitle(subtitle)
            })
        };
        commands.extend(management_commands());
        commands.extend(
            [
                (
                    "settings",
                    "Window Management Settings",
                    "Gaps, cycling, aliases and shortcuts",
                ),
                (
                    "new-preset",
                    "Create Window Management Command",
                    "Save a reusable window position",
                ),
                (
                    "presets",
                    "Manage Window Management Commands",
                    "Configure built-in and custom commands",
                ),
                (
                    "capture-layout",
                    "Save Current Window Layout",
                    "Capture open windows and their work areas",
                ),
                (
                    "new-layout",
                    "Create Window Layout",
                    "Choose windows to arrange together",
                ),
                (
                    "move-exact",
                    "Move Window",
                    "Set its position on the current work area",
                ),
                (
                    "resize-exact",
                    "Resize Window",
                    "Set its width and height in pixels",
                ),
                (
                    "choose-display",
                    "Move to Display",
                    "Choose a destination monitor",
                ),
                (
                    "window-grid",
                    "Toggle Window Grid",
                    "Choose a rectangular region with the keyboard or mouse",
                ),
                (
                    "layouts",
                    "Manage Window Layouts",
                    "Apply or edit a saved arrangement",
                ),
            ]
            .into_iter()
            .filter_map(|(id, title, description)| make(id, title, description)),
        );
        commands.extend(settings.presets.iter().filter_map(|(id, preset)| {
            settings.operation(id)?;
            make(id.as_str(), &preset.name, "Custom window command")
        }));
        commands.extend(
            settings
                .layouts
                .iter()
                .filter_map(|(id, layout)| make(id.as_str(), &layout.name, "Saved window layout")),
        );
        commands.retain(|command| {
            !settings
                .commands
                .get(command.id.local())
                .is_some_and(|entry| entry.disabled)
        });
        for command in &mut commands {
            if let Some(entry) = settings.commands.get(command.id.local()) {
                if !entry.alias.is_empty() {
                    command.alias = Some(entry.alias.clone());
                }
                if !entry.hotkey.is_empty() {
                    command.subtitle = Some(format!(
                        "{} · {}",
                        command.subtitle.as_deref().unwrap_or("Window"),
                        entry.hotkey
                    ));
                }
            }
        }
    }
    FeatureCommandProvider::new(WINDOW_PROVIDER_NAME, WINDOW_PROVIDER_PRIORITY, commands)
}

#[cfg(test)]
mod tests {
    use ansa_platform_api::window::WindowBounds;

    use super::*;

    #[test]
    fn commands_include_the_manager_and_each_window() {
        let windows = vec![WindowInfo::new(
            42,
            "Notes",
            "notepad",
            7,
            WindowBounds {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            false,
            Some(0),
            WindowState::Normal,
        )];
        let commands = window_commands(&windows);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id.as_str(), WINDOW_MANAGE_COMMAND_ID);
        assert_eq!(commands[1].id.as_str(), "window:42");
        assert!(
            commands[1]
                .subtitle
                .as_deref()
                .unwrap()
                .contains("display 1")
        );
    }

    #[test]
    fn an_empty_snapshot_still_exposes_the_manager() {
        let commands = window_commands(&[]);
        assert_eq!(commands.len(), 1);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unix_provider_publishes_settings_and_workspace_actions() {
        let ids = [
            "left-half",
            "switch-workspace",
            "switch-next-workspace",
            "switch-previous-workspace",
            "move-to-workspace",
        ];
        let provider = unix_window_provider(&[], &ids, &WindowSettings::default());
        let titles = provider
            .commands()
            .iter()
            .map(|command| command.id.local())
            .collect::<Vec<_>>();
        for expected in ["settings", "switch-workspace", "move-to-workspace"] {
            assert!(titles.contains(&expected), "missing {expected}");
        }
    }
}
