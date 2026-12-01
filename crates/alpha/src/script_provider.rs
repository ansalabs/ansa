//! Script search provider and command construction.
//!
//! Commands carry a bounded display summary, never environment values or output
//! history. Execution is owned by the shell through [`ansa_scripts::ScriptRunner`].

use ansa_domain::{Command, CommandId, CommandKind};
use ansa_scripts::ScriptLibrary;

use crate::feature_provider::FeatureCommandProvider;

/// Stable provider name.
pub const SCRIPT_PROVIDER_NAME: &str = "scripts";
/// Provider priority after snippets and before the catalog.
pub const SCRIPT_PROVIDER_PRIORITY: i32 = -20;
/// Command that opens the script manager.
pub const SCRIPT_MANAGE_COMMAND_ID: &str = "script:manage";
/// Maximum characters of the program/arguments summary.
const MAX_SUMMARY_CHARS: usize = 96;

fn bounded(value: &str, limit: usize) -> String {
    let mut value: String = value.chars().take(limit).collect();
    if value.chars().count() == limit {
        value.push('…');
    }
    value
}

fn summary(script: &ansa_scripts::Script) -> String {
    if !script.description.trim().is_empty() {
        return bounded(script.description.trim(), MAX_SUMMARY_CHARS);
    }
    let mut text = script.program.clone();
    for argument in &script.args {
        text.push(' ');
        text.push_str(argument);
        if text.chars().count() >= MAX_SUMMARY_CHARS {
            break;
        }
    }
    bounded(&text, MAX_SUMMARY_CHARS)
}

/// Builds the command snapshot for the current script library.
pub fn script_commands(library: &ScriptLibrary) -> Vec<Command> {
    let count = library.len();
    let manage = Command::new(
        CommandId::parse(SCRIPT_MANAGE_COMMAND_ID).expect("static script command id"),
        "Scripts",
        CommandKind::Feature {
            namespace: "script".into(),
        },
    )
    .with_search_role(ansa_domain::SearchRole::Scripts)
    .with_subtitle(if count == 0 {
        "Run a local script with streamed output".to_owned()
    } else {
        format!("{count} saved script{}", if count == 1 { "" } else { "s" })
    })
    .with_keywords(["script", "scripts", "run command"]);

    let mut commands = vec![manage];
    for script in library.iter() {
        let Ok(id) = CommandId::from_parts("script", script.id.as_str()) else {
            continue;
        };
        let mut command = Command::new(
            id,
            script.name.clone(),
            CommandKind::Feature {
                namespace: "script".into(),
            },
        )
        .with_search_role(ansa_domain::SearchRole::Script)
        .with_subtitle(summary(script));
        if let Some(keyword) = &script.keyword {
            command = command.with_alias(keyword);
        }
        commands.push(command);
    }
    commands
}

/// Builds the registered provider for a script library.
pub fn script_provider(library: &ScriptLibrary) -> FeatureCommandProvider {
    FeatureCommandProvider::new(
        SCRIPT_PROVIDER_NAME,
        SCRIPT_PROVIDER_PRIORITY,
        script_commands(library),
    )
}

#[cfg(test)]
mod tests {
    use ansa_scripts::{Script, ScriptId};

    use super::*;

    #[test]
    fn commands_expose_the_manager_and_bounded_summaries() {
        let mut library = ScriptLibrary::new();
        let script = Script::new(ScriptId::new("demo").expect("id"), "Echo", "cmd")
            .expect("script")
            .with_args(vec!["/C".into(), "echo hi".into()])
            .expect("args");
        library.insert(script).expect("insert");

        let commands = script_commands(&library);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id.as_str(), SCRIPT_MANAGE_COMMAND_ID);
        assert_eq!(commands[1].id.as_str(), "script:demo");
        assert_eq!(commands[1].subtitle.as_deref(), Some("cmd /C echo hi"));
    }
}
