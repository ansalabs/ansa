//! Shared search-provider adapter for first-party local features.
//!
//! Feature crates do not depend on `ansa-alpha`, so the launcher composition
//! builds a bounded command snapshot here and reuses the indexed ranker. A
//! provider never performs I/O: callers rebuild the snapshot after a mutation
//! and register it with [`crate::FeatureRegistry::register_provider`], which
//! replaces the previous provider with the same name.

use ansa_domain::Command;
use ansa_search::CatalogIndex;

use crate::{SearchProvider, SearchQuery, SearchResult};

/// A ranked, in-memory snapshot of one feature's commands.
#[derive(Debug)]
pub struct FeatureCommandProvider {
    name: String,
    priority: i32,
    commands: Vec<Command>,
    index: CatalogIndex,
}

impl FeatureCommandProvider {
    /// Builds a provider over an already-validated command snapshot.
    pub fn new(name: impl Into<String>, priority: i32, commands: Vec<Command>) -> Self {
        let index = CatalogIndex::new(&commands);
        Self {
            name: name.into(),
            priority,
            commands,
            index,
        }
    }

    /// Current command snapshot.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }
}

impl SearchProvider for FeatureCommandProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn priority(&self) -> i32 {
        self.priority
    }

    fn ready(&self) -> bool {
        true
    }

    fn query(&self, query: SearchQuery<'_>) -> Vec<SearchResult> {
        // The launcher's empty-query surface is the application catalog. A
        // feature must not displace it just by existing; feature commands are
        // discovered by typing their name or keyword.
        if query.text.trim().is_empty() {
            return Vec::new();
        }
        let ranked =
            self.index
                .rank_bounded(&self.commands, query.text, query.signals, query.limit);
        let total = ranked.len();
        ranked
            .into_iter()
            .enumerate()
            .map(|(index, result)| {
                // The ranker's ordering is authoritative; this score only keeps
                // the contract's provider-local "higher is better" shape.
                let score = (total.saturating_sub(index)).min(u32::MAX as usize) as u32;
                SearchResult::new(result.command.clone(), score)
                    .with_relevance(result.tier, result.quality)
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use ansa_domain::{CommandId, CommandKind};

    use super::*;
    use crate::FeatureRegistry;

    fn command(id: &str, title: &str) -> Command {
        Command::new(
            CommandId::parse(id).expect("id"),
            title,
            CommandKind::Feature {
                namespace: "snippet".into(),
            },
        )
    }

    #[test]
    fn feature_commands_join_the_registry_path_but_not_the_empty_query() {
        let mut registry = FeatureRegistry::new();
        registry.register_provider(FeatureCommandProvider::new(
            "snippets",
            -30,
            vec![command("snippet:greeting", "Greeting")],
        ));
        let empty = registry.search("", 10);
        assert!(
            empty.is_empty(),
            "features must not replace the empty catalog"
        );
        let matches = registry.search("greet", 10);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].command.id.as_str(), "snippet:greeting");
        assert!(
            matches[0].command.kind.label().eq("Snippet"),
            "feature commands keep their namespace label"
        );
    }

    #[test]
    fn a_feature_provider_respects_the_caller_limit() {
        let registry = FeatureCommandProvider::new(
            "clipboard",
            -40,
            (0..8)
                .map(|index| command(&format!("clipboard:{index}"), "clip"))
                .collect(),
        );
        let signals = ansa_search::SearchSignals::new();
        let results = registry.query(crate::SearchQuery {
            text: "clip",
            limit: 3,
            signals: &signals,
        });
        assert_eq!(results.len(), 3);
    }

    #[test]
    fn balances_catalog_and_feature_relevance_before_applying_the_shared_limit() {
        use ansa_domain::{BuiltinCommand, SearchRole};
        let mut registry = FeatureRegistry::new();
        registry.register_provider(FeatureCommandProvider::new(
            "clipboard",
            -40,
            vec![
                command("clipboard:1", "Snippet documentation draft")
                    .with_search_role(SearchRole::ClipboardText),
                command("clipboard:2", "Scrit search notes")
                    .with_search_role(SearchRole::ClipboardText),
            ],
        ));
        let mut snippets = crate::snippet_commands(&ansa_snippets::SnippetLibrary::new());
        snippets.push(command("snippet:reply", "Customer reply").with_alias("reply"));
        registry.register_provider(FeatureCommandProvider::new("snippets", -30, snippets));
        let mut scripts = crate::script_commands(&ansa_scripts::ScriptLibrary::new());
        scripts.push(command("script:notes", "Refresh notes").with_alias("notes"));
        registry.register_provider(FeatureCommandProvider::new("scripts", -20, scripts));
        registry.register_provider(crate::window_provider(&[]));
        registry.register_provider(FeatureCommandProvider::new(
            "clipboard-manager",
            -10,
            crate::clipboard_commands(&[]),
        ));
        registry.register_provider(crate::CatalogSearchProvider::new(vec![
            BuiltinCommand::Settings.command(),
            Command::new(
                CommandId::parse("app:notepad").unwrap(),
                "Notepad",
                CommandKind::Application {
                    path: "notepad.exe".into(),
                },
            ),
        ]));
        for (query, expected) in [
            ("snipp", "snippet:manage"),
            ("snippet", "snippet:manage"),
            ("scrit", "script:manage"),
            ("script", "script:manage"),
            ("clipboard", "clipboard:manage"),
            (
                "window",
                if cfg!(windows) {
                    "window:catalog"
                } else {
                    "window:manage"
                },
            ),
            ("settings", "builtin:settings"),
            ("notepad", "app:notepad"),
            ("reply", "snippet:reply"),
            ("notes", "script:notes"),
            ("scrit search notes", "clipboard:2"),
        ] {
            assert_eq!(
                registry.search(query, 1)[0].command.id.as_str(),
                expected,
                "{query}"
            );
        }
        #[cfg(windows)]
        for (query, expected) in [
            ("Left Half", "window:left-half"),
            ("Right Half", "window:right-half"),
            ("top left quarter", "window:top-left-quarter"),
            ("next display", "window:next-display"),
            ("switch windows", "window:manage"),
        ] {
            assert_eq!(
                registry.search(query, 1)[0].command.id.as_str(),
                expected,
                "{query}"
            );
        }
    }
}
