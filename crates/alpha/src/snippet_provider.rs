//! Snippet search provider and command construction.
//!
//! Snippets are user content. Commands carry only a bounded display preview and
//! search excerpt; the full body is never indexed or placed on the clipboard by
//! this module.

use ansa_domain::{Command, CommandId, CommandKind};
use ansa_snippets::SnippetLibrary;

use crate::feature_provider::FeatureCommandProvider;

/// Stable provider name.
pub const SNIPPET_PROVIDER_NAME: &str = "snippets";
/// Provider priority: before the catalog, after clipboard rows.
pub const SNIPPET_PROVIDER_PRIORITY: i32 = -30;
/// Command that opens the snippet manager/editor.
pub const SNIPPET_MANAGE_COMMAND_ID: &str = "snippet:manage";
/// Maximum body characters used as a search excerpt.
const MAX_SEARCH_EXCERPT_CHARS: usize = 256;
/// Maximum subtitle characters rendered for a snippet row.
const MAX_SUBTITLE_CHARS: usize = 96;

fn excerpt(value: &str, limit: usize) -> String {
    let mut excerpt: String = value
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(limit)
        .collect();
    if excerpt.chars().count() == limit {
        excerpt.push('…');
    }
    excerpt
}

/// Builds the command snapshot for the current snippet library.
///
/// The first command always opens the manager, even when the library is empty.
pub fn snippet_commands(library: &SnippetLibrary) -> Vec<Command> {
    let count = library.len();
    let manage = Command::new(
        CommandId::parse(SNIPPET_MANAGE_COMMAND_ID).expect("static snippet command id"),
        "Snippets",
        CommandKind::Feature {
            namespace: "snippet".into(),
        },
    )
    .with_search_role(ansa_domain::SearchRole::Snippets)
    .with_subtitle(if count == 0 {
        "Create a reusable text snippet".to_owned()
    } else {
        format!("{count} saved snippet{}", if count == 1 { "" } else { "s" })
    })
    .with_keywords(["snippet", "snippets", "text expansion"]);

    let mut commands = vec![manage];
    for snippet in library.iter() {
        let Ok(id) = CommandId::from_parts("snippet", snippet.id().as_str()) else {
            continue;
        };
        let subtitle = excerpt(snippet.body(), MAX_SUBTITLE_CHARS);
        let mut command = Command::new(
            id,
            snippet.name(),
            CommandKind::Feature {
                namespace: "snippet".into(),
            },
        )
        .with_search_role(ansa_domain::SearchRole::Snippet)
        .with_subtitle(subtitle)
        .with_keywords(
            snippet
                .tags()
                .iter()
                .cloned()
                .chain(std::iter::once(excerpt(
                    snippet.body(),
                    MAX_SEARCH_EXCERPT_CHARS,
                ))),
        );
        if let Some(keyword) = snippet.keyword() {
            command = command.with_alias(keyword);
        }
        commands.push(command);
    }
    commands
}

/// Builds the registered provider for a snippet library.
pub fn snippet_provider(library: &SnippetLibrary) -> FeatureCommandProvider {
    FeatureCommandProvider::new(
        SNIPPET_PROVIDER_NAME,
        SNIPPET_PROVIDER_PRIORITY,
        snippet_commands(library),
    )
}

#[cfg(test)]
mod tests {
    use ansa_snippets::{Snippet, SnippetId};

    use super::*;

    fn snippet(id: &str, name: &str, keyword: Option<&str>, body: &str) -> Snippet {
        Snippet::new(
            SnippetId::parse(id).expect("id"),
            name,
            keyword.map(str::to_owned),
            body,
            ["tag".to_owned()],
            1,
        )
        .expect("snippet")
    }

    #[test]
    fn commands_include_the_manager_and_every_snippet() {
        let mut library = SnippetLibrary::new();
        library
            .insert_loaded(snippet(
                "00000000000000000000000000000001",
                "Greeting",
                Some("hi"),
                "Hello there\nSecond line",
            ))
            .expect("insert");
        let commands = snippet_commands(&library);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id.as_str(), SNIPPET_MANAGE_COMMAND_ID);
        assert_eq!(
            commands[1].id.as_str(),
            "snippet:00000000000000000000000000000001"
        );
        assert_eq!(commands[1].alias.as_deref(), Some("hi"));
        assert_eq!(commands[1].subtitle.as_deref(), Some("Hello there"));
        assert!(matches!(
            commands[1].kind,
            CommandKind::Feature { ref namespace } if namespace == "snippet"
        ));
    }

    #[test]
    fn an_empty_library_still_exposes_the_manager() {
        let commands = snippet_commands(&SnippetLibrary::new());
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].id.as_str(), SNIPPET_MANAGE_COMMAND_ID);
    }
}
