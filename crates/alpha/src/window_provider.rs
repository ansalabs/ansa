//! Window search provider and command construction.
//!
//! Window identities are snapshot-scoped: rebuild the provider after a refresh
//! or after an action reports `NotFound`. Query never enumerates windows itself.

use ansa_domain::{Command, CommandId, CommandKind};
use ansa_platform_api::window::{WindowInfo, WindowState};

use crate::feature_provider::FeatureCommandProvider;

/// Stable provider name.
pub const WINDOW_PROVIDER_NAME: &str = "windows";
/// Provider priority after scripts and before the catalog.
pub const WINDOW_PROVIDER_PRIORITY: i32 = -10;
/// Command that opens the window manager.
pub const WINDOW_MANAGE_COMMAND_ID: &str = "window:manage";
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
        "Window Actions",
        CommandKind::Feature {
            namespace: "window".into(),
        },
    )
    .with_subtitle(if count == 0 {
        "Focus, snap or move an open window".to_owned()
    } else {
        format!("{count} open window{}", if count == 1 { "" } else { "s" })
    })
    .with_keywords(["window", "windows", "focus", "snap", "move"]);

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
            .with_subtitle(format!(
                "{}{} · {}{}",
                bounded(&window.app, 48),
                if window.focused { " · focused" } else { "" },
                state_label(window.state),
                display
            ))
            .with_keywords(["window", "focus"]),
        );
    }
    commands
}

/// Builds the registered provider for a window snapshot.
pub fn window_provider(windows: &[WindowInfo]) -> FeatureCommandProvider {
    FeatureCommandProvider::new(
        WINDOW_PROVIDER_NAME,
        WINDOW_PROVIDER_PRIORITY,
        window_commands(windows),
    )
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
}
