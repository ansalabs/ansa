//! Composes the searchable alpha catalog and the calculator/emoji side channels.
//!
//! Calculator routing is deliberately delegated to the public
//! [`ansa_core::query::route_query`] entry point. The trigger is therefore the
//! same one the core and GPUI already use: an explicit `=` prefix, or a
//! digit-containing string made only of whitespace and `+ - * / ( ) .`.
//! Application names such as `7-Zip` and `1Password` are never swallowed.

use std::collections::BTreeMap;
use std::fmt;

use ansa_core::{Engine, query::QueryRoute, query::route_query};
use ansa_domain::{BuiltinCommand, Command, CommandId, CommandKind};
use ansa_platform_windows::AppEntry;
use ansa_quicklinks::{
    Library, OpenPolicy, Opener, OpenerAvailability, OpenerProbe, StaticOpenerProbe, TargetKind,
};
use ansa_search::{CatalogIndex, MatchQuality, MatchTier};

use crate::error::AlphaError;
use crate::feature_registry::{SearchProvider, SearchQuery, SearchResult as ProviderSearchResult};

/// Stable provider name for the composed command catalog.
pub const CATALOG_PROVIDER_NAME: &str = "catalog";

/// Providers with a lower priority run first. The catalog is the baseline.
pub const CATALOG_PROVIDER_PRIORITY: i32 = 0;

/// The catalog as a [`SearchProvider`].
///
/// The shell registers one instance and replaces it whenever the catalog
/// changes. Ranking uses the caller's read-only [`ansa_search::SearchSignals`]
/// snapshot, so favorites, usage and recency keep working without hidden
/// global state, and private mode is honoured the same way as the engine.
///
/// `query.limit` bounds both matching work and returned rows. The provider
/// never performs I/O and never logs the query.
pub struct CatalogSearchProvider {
    commands: Vec<Command>,
    index: CatalogIndex,
}

impl CatalogSearchProvider {
    /// Builds a provider from a composed catalog snapshot.
    pub fn new(commands: Vec<Command>) -> Self {
        let index = CatalogIndex::new(&commands);
        Self { commands, index }
    }

    /// Builds a provider by cloning an existing slice.
    pub fn from_commands(commands: &[Command]) -> Self {
        Self::new(commands.to_vec())
    }

    /// The exact commands this provider ranks.
    pub fn commands(&self) -> &[Command] {
        &self.commands
    }

    /// Replaces the catalog snapshot in place and rebuilds the index.
    pub fn replace_catalog(&mut self, commands: Vec<Command>) {
        self.index = CatalogIndex::new(&commands);
        self.commands = commands;
    }

    /// Ranks and converts to the provider result type.
    ///
    /// The conversion is explicit so the score contract stays visible: the
    /// registry merges shared match tiers/quality; `score` remains local to
    /// this provider.
    pub fn rank(
        &self,
        text: &str,
        signals: &ansa_search::SearchSignals,
        limit: usize,
    ) -> Vec<ProviderSearchResult> {
        self.index
            .rank_bounded(&self.commands, text, signals, limit)
            .into_iter()
            .map(|result| {
                ProviderSearchResult::new(
                    result.command.clone(),
                    provider_score(result.tier, result.quality),
                )
                .with_relevance(result.tier, result.quality)
            })
            .collect()
    }
}

impl SearchProvider for CatalogSearchProvider {
    fn name(&self) -> &str {
        CATALOG_PROVIDER_NAME
    }

    fn priority(&self) -> i32 {
        CATALOG_PROVIDER_PRIORITY
    }

    fn ready(&self) -> bool {
        // The snapshot is in memory and complete at construction time.
        true
    }

    fn query(&self, query: SearchQuery<'_>) -> Vec<ProviderSearchResult> {
        self.rank(query.text, query.signals, query.limit)
    }
}

/// Maps the documented tier/quality ordering onto a larger-is-better score.
///
/// Tier dominates; quality only breaks ties inside a tier. The exact numeric
/// value is provider-local and must not be compared across providers.
fn provider_score(tier: MatchTier, quality: MatchQuality) -> u32 {
    let base: u32 = match tier {
        MatchTier::ExactAlias => 6_000_000,
        MatchTier::ExactTitle => 5_000_000,
        MatchTier::TitlePrefix => 4_000_000,
        MatchTier::Token => 3_000_000,
        MatchTier::Fuzzy => 2_000_000,
        MatchTier::Fallback => 1_000_000,
    };
    let penalty = u32::from(quality.field)
        .saturating_mul(100_000)
        .saturating_add((quality.start.min(99_999) as u32).saturating_mul(10))
        .saturating_add(quality.span.min(999) as u32)
        .saturating_add(quality.gaps.min(999) as u32);
    base.saturating_sub(penalty)
}

/// One bounded emoji result with its licensed dataset metadata available from
/// [`crate::emoji_info`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmojiHit {
    /// The exact base grapheme to copy.
    pub grapheme: String,
    /// Human-readable English name.
    pub name: String,
    /// Curated group.
    pub group: String,
    /// Accessible base name.
    pub accessible_name: String,
    /// Skin-tone and other variant graphemes with their accessible names.
    pub variants: Vec<(String, String)>,
}

/// Whether a query was handled as a catalog search or local arithmetic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// Ranked catalog search, with optional emoji hits.
    Search,
    /// Local calculator evaluation.
    Calculator,
}

/// The combined result of one alpha query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchOutcome {
    /// Which route handled the query.
    pub kind: QueryKind,
    /// Ranked commands for a search query; empty for calculator queries.
    pub commands: Vec<Command>,
    /// Formatted value or human-readable calculator error.
    pub calculator: Option<Result<String, String>>,
    /// Bounded emoji hits for a non-empty search query.
    pub emoji: Vec<EmojiHit>,
}

/// A quicklink that was intentionally left out of the launchable catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedQuicklink {
    /// Stable quicklink identity.
    pub id: String,
    /// Display title at composition time.
    pub title: String,
    /// Why it cannot be represented as a directly launchable command.
    pub reason: QuicklinkSkipReason,
}

/// Why a persisted quicklink was not composed into the launchable catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuicklinkSkipReason {
    /// The template declares required arguments, so there is no single target.
    RequiredArguments,
    /// The opener is not a web-compatible opener used by this catalog.
    UnsupportedOpener {
        /// User-facing opener label.
        opener: &'static str,
    },
    /// Preview/target resolution failed.
    Unresolved {
        /// User-facing resolution error.
        reason: String,
    },
    /// The resolved target is a local path, not an HTTP(S) URL.
    NotWebTarget {
        /// Stable target-kind label.
        target_kind: &'static str,
    },
    /// The static opener probe reports the opener as unavailable.
    OpenerUnavailable {
        /// User-facing reason.
        reason: String,
    },
    /// A resolved target still contained an unresolved placeholder.
    PlaceholderTarget,
}

impl fmt::Display for QuicklinkSkipReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RequiredArguments => formatter.write_str("required arguments are not supplied"),
            Self::UnsupportedOpener { opener } => write!(
                formatter,
                "opener {opener} is not supported by the web launch path"
            ),
            Self::Unresolved { reason } => write!(formatter, "preview failed: {reason}"),
            Self::NotWebTarget { target_kind } => write!(
                formatter,
                "resolved target kind {target_kind} is not an HTTP(S) URL"
            ),
            Self::OpenerUnavailable { reason } => {
                write!(formatter, "opener is unavailable: {reason}")
            }
            Self::PlaceholderTarget => {
                formatter.write_str("resolved target still contains an unresolved placeholder")
            }
        }
    }
}

/// Result of composing the alpha catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogComposition {
    /// Commands that can be searched and acted on directly.
    pub commands: Vec<Command>,
    /// Enabled quicklinks intentionally omitted from `commands`, with reasons.
    pub skipped_quicklinks: Vec<SkippedQuicklink>,
}

impl CatalogComposition {
    /// Number of directly launchable quicklink commands.
    pub fn launchable_quicklinks(&self) -> usize {
        self.commands
            .iter()
            .filter(|command| matches!(command.kind, CommandKind::Quicklink { .. }))
            .count()
    }
}

/// Builds the alpha catalog: built-ins, discovered applications (including
/// packaged and broken entries), and every enabled quicklink that resolves to a
/// directly launchable HTTP(S) target.
///
/// Quicklinks are resolved through the public preview/target policy with their
/// declared defaults. A quicklink is emitted only when:
///
/// * it declares no required arguments;
/// * its opener is [`Opener::Browser`] or [`Opener::DefaultApp`];
/// * preview succeeds and the resolved target kind is [`TargetKind::WebUrl`];
/// * the opener is available to a static [`StaticOpenerProbe`];
/// * the resolved target still contains no `{`/`}` placeholder.
///
/// Required-argument, local-path, FileManager, unsafe and unresolvable
/// quicklinks are omitted and reported in [`CatalogComposition::skipped_quicklinks`].
/// The raw `template().source()` is never used as a launch target.
///
/// The static probe cannot know whether the operating system currently has a
/// browser registered; the platform `open_url` path performs its own launch-time
/// validation.
pub fn compose_catalog(
    quicklinks: &Library,
    apps: &[AppEntry],
) -> Result<CatalogComposition, AlphaError> {
    let mut commands: Vec<Command> = BuiltinCommand::ALL
        .into_iter()
        .map(|builtin| {
            let subtitle = match builtin {
                BuiltinCommand::Settings => "Local settings and capability status",
                BuiltinCommand::RefreshApplications => "Rescan the Windows application catalog",
                BuiltinCommand::About => "About this alpha build",
            };
            builtin
                .command()
                .with_subtitle(subtitle)
                .with_keywords(["ansa", "builtin"])
        })
        .collect();

    for app in apps {
        let id = CommandId::new(&app.id).map_err(|error| {
            AlphaError::Catalog(format!(
                "application entry {:?} has an invalid identity: {error}",
                app.title
            ))
        })?;
        let subtitle = if let Some(reason) = &app.broken {
            format!("Broken shortcut · {reason} · refresh required")
        } else if app.packaged {
            "Packaged application · Windows".to_owned()
        } else {
            "Application · Windows Start Menu".to_owned()
        };
        let mut keywords = vec!["application".to_owned(), "app".to_owned()];
        if app.packaged {
            keywords.push("packaged".to_owned());
        }
        commands.push(
            Command::new(
                id,
                app.title.clone(),
                CommandKind::Application {
                    path: app.path.clone(),
                },
            )
            .with_subtitle(subtitle)
            .with_keywords(keywords),
        );
    }

    let probe = StaticOpenerProbe::all_available();
    let defaults = BTreeMap::new();
    let mut skipped_quicklinks = Vec::new();

    for link in quicklinks.list() {
        if !link.enabled() {
            continue;
        }
        let id = link.id().to_string();
        let title = link.title().to_owned();

        if link
            .template()
            .arguments()
            .iter()
            .any(|argument| argument.required)
        {
            skipped_quicklinks.push(SkippedQuicklink {
                id,
                title,
                reason: QuicklinkSkipReason::RequiredArguments,
            });
            continue;
        }

        if !matches!(link.opener(), Opener::Browser | Opener::DefaultApp) {
            skipped_quicklinks.push(SkippedQuicklink {
                id,
                title,
                reason: QuicklinkSkipReason::UnsupportedOpener {
                    opener: link.opener().label(),
                },
            });
            continue;
        }

        let preview =
            match quicklinks.preview(link, &defaults, OpenPolicy::with_local_paths(), &probe) {
                Ok(preview) => preview,
                Err(error) => {
                    skipped_quicklinks.push(SkippedQuicklink {
                        id,
                        title,
                        reason: QuicklinkSkipReason::Unresolved {
                            reason: error.to_string(),
                        },
                    });
                    continue;
                }
            };

        if preview.target_kind() != TargetKind::WebUrl {
            skipped_quicklinks.push(SkippedQuicklink {
                id,
                title,
                reason: QuicklinkSkipReason::NotWebTarget {
                    target_kind: preview.target_kind().label(),
                },
            });
            continue;
        }

        let availability = probe.probe(preview.opener());
        if !availability.is_available() {
            let reason = match availability {
                OpenerAvailability::Unavailable { reason } => reason,
                OpenerAvailability::Available => String::new(),
            };
            skipped_quicklinks.push(SkippedQuicklink {
                id,
                title,
                reason: QuicklinkSkipReason::OpenerUnavailable { reason },
            });
            continue;
        }

        let target = preview.target();
        if target.trim().is_empty() || target.contains('{') || target.contains('}') {
            skipped_quicklinks.push(SkippedQuicklink {
                id,
                title,
                reason: QuicklinkSkipReason::PlaceholderTarget,
            });
            continue;
        }

        let command_id = CommandId::new(&id).map_err(|error| {
            AlphaError::Catalog(format!(
                "quicklink {:?} has an invalid identity: {error}",
                link.title()
            ))
        })?;
        let mut keywords = vec!["quicklink".to_owned(), "link".to_owned()];
        keywords.extend(link.tags().iter().cloned());
        let mut command = Command::new(
            command_id,
            link.title(),
            CommandKind::Quicklink {
                url: target.to_owned(),
            },
        )
        .with_subtitle(if link.alias().is_some() {
            "Quicklink · alias available"
        } else {
            "Quicklink"
        })
        .with_keywords(keywords);
        if let Some(alias) = link.alias() {
            command = command.with_alias(alias);
        }
        commands.push(command);
    }

    Ok(CatalogComposition {
        commands,
        skipped_quicklinks,
    })
}

/// Searches the embedded emoji dataset with the crate's own result bound.
pub fn search_emoji(query: &str, limit: usize) -> Result<Vec<EmojiHit>, AlphaError> {
    let hits =
        ansa_emoji::search(query, limit).map_err(|error| AlphaError::Emoji(error.to_string()))?;
    Ok(hits
        .into_iter()
        .map(|hit| EmojiHit {
            grapheme: hit.entry.base().to_owned(),
            name: hit.entry.name().to_owned(),
            group: hit.entry.group().to_owned(),
            accessible_name: hit.entry.accessible_name().to_owned(),
            variants: hit
                .entry
                .variants()
                .iter()
                .map(|variant| {
                    (
                        variant.grapheme().to_owned(),
                        variant.accessible_name().to_owned(),
                    )
                })
                .collect(),
        })
        .collect())
}

/// Runs one alpha query against an already-composed catalog.
///
/// Calculator queries return no commands and no emoji so a numeric-looking
/// application name can never be launched by accident when the user explicitly
/// asked for arithmetic.
pub fn search_catalog(
    catalog: &[Command],
    query: &str,
    emoji_limit: usize,
) -> Result<SearchOutcome, AlphaError> {
    match route_query(query) {
        QueryRoute::Calculator(result) => Ok(SearchOutcome {
            kind: QueryKind::Calculator,
            commands: Vec::new(),
            calculator: Some(match result {
                Ok(value) => Ok(value.format()),
                Err(error) => Err(error.to_string()),
            }),
            emoji: Vec::new(),
        }),
        QueryRoute::Search => {
            let mut engine = Engine::new(catalog.to_vec());
            engine.set_query(query);
            let emoji = if query.trim().is_empty() {
                Vec::new()
            } else {
                search_emoji(query, emoji_limit)?
            };
            Ok(SearchOutcome {
                kind: QueryKind::Search,
                commands: engine.results().to_vec(),
                calculator: None,
                emoji,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ansa_search::{SearchSignals, rank_bounded};

    fn command(id: &str, title: &str) -> Command {
        Command::new(
            CommandId::parse(id).expect("test command id"),
            title,
            CommandKind::Builtin(BuiltinCommand::About),
        )
    }

    fn ids(results: &[ProviderSearchResult]) -> Vec<&str> {
        results
            .iter()
            .map(|result| result.command.id.as_str())
            .collect()
    }

    fn corpus() -> Vec<Command> {
        let mut settings = command("app:settings", "Settings");
        settings.alias = Some("prefs".into());

        let mut terminal = command("app:terminal", "Windows Terminal");
        terminal.keywords = vec!["console".into(), "shell".into()];

        vec![
            settings,
            terminal,
            command("app:term", "Term"),
            command("app:terminal-prefix", "Terminal"),
            command("app:fuzzy", "The Remote Machine"),
            command("app:alpha", "Alpha"),
            command("app:beta", "Beta"),
        ]
    }

    #[test]
    fn provider_identity_priority_and_readiness() {
        let provider = CatalogSearchProvider::from_commands(&corpus());
        assert_eq!(provider.name(), CATALOG_PROVIDER_NAME);
        assert_eq!(provider.priority(), CATALOG_PROVIDER_PRIORITY);
        assert!(provider.ready());
        assert_eq!(provider.commands().len(), corpus().len());
    }

    #[test]
    fn empty_query_returns_bounded_browse_order() {
        let provider = CatalogSearchProvider::from_commands(&corpus());
        let signals = SearchSignals::new();
        let results = provider.rank("", &signals, 100);
        let expected: Vec<&str> = rank_bounded(provider.commands(), "", &signals, 100)
            .iter()
            .map(|result| result.command.id.as_str())
            .collect();
        assert_eq!(ids(&results), expected);
        assert_eq!(results.len(), provider.commands().len());
    }

    #[test]
    fn query_limit_is_honoured_including_zero() {
        let provider = CatalogSearchProvider::from_commands(&corpus());
        let signals = SearchSignals::new();
        assert!(provider.rank("", &signals, 0).is_empty());
        assert!(provider.rank("term", &signals, 0).is_empty());
        assert_eq!(provider.rank("", &signals, 1).len(), 1);
        assert_eq!(provider.rank("term", &signals, 2).len(), 2);
        let all = provider.rank("", &signals, usize::MAX);
        assert_eq!(provider.rank("", &signals, all.len()).len(), all.len());
    }

    #[test]
    fn exact_ranks_before_prefix_before_fuzzy() {
        let provider = CatalogSearchProvider::from_commands(&[
            command("app:fuzzy", "The Remote Machine"),
            command("app:prefix", "Terminal"),
            command("app:exact", "Term"),
        ]);
        let results = provider.rank("term", &SearchSignals::new(), 10);
        assert_eq!(ids(&results), vec!["app:exact", "app:prefix", "app:fuzzy"]);
    }

    #[test]
    fn alias_matches_a_command() {
        let provider = CatalogSearchProvider::from_commands(&corpus());
        let results = provider.rank("prefs", &SearchSignals::new(), 10);
        assert_eq!(ids(&results), vec!["app:settings"]);
    }

    #[test]
    fn favorites_reorder_only_within_a_tier() {
        let commands = vec![
            command("app:exact", "Term"),
            command("app:fuzzy", "The Remote Machine"),
        ];
        let provider = CatalogSearchProvider::from_commands(&commands);
        let mut signals = SearchSignals::new();
        signals.set_favorite(&commands[1].id, true);

        // The favorite fuzzy match cannot cross above the exact title.
        let results = provider.rank("term", &signals, 10);
        assert_eq!(ids(&results), vec!["app:exact", "app:fuzzy"]);

        // Within the browse tier, the favorite does move first.
        let results = provider.rank("", &signals, 10);
        assert_eq!(ids(&results), vec!["app:fuzzy", "app:exact"]);
    }

    #[test]
    fn returned_commands_match_search_rank_bounded_on_the_same_corpus() {
        let provider = CatalogSearchProvider::from_commands(&corpus());
        let mut signals = SearchSignals::new();
        signals.set_favorite(&provider.commands()[0].id, true);
        signals.record_use(&provider.commands()[1].id);

        for text in ["", "term", "prefs", "console", "zzzz", "The Remote Machine"] {
            for limit in [0usize, 1, 2, 100] {
                let expected: Vec<&str> = rank_bounded(provider.commands(), text, &signals, limit)
                    .iter()
                    .map(|result| result.command.id.as_str())
                    .collect();
                assert_eq!(
                    ids(&provider.rank(text, &signals, limit)),
                    expected,
                    "text {text:?}, limit {limit}"
                );
            }
        }
    }

    #[test]
    fn replace_catalog_rebuilds_the_index() {
        let mut provider = CatalogSearchProvider::from_commands(&corpus());
        let replacement = vec![command("app:replacement", "Replacement App")];
        provider.replace_catalog(replacement);

        let signals = SearchSignals::new();
        assert_eq!(provider.commands().len(), 1);
        assert_eq!(
            ids(&provider.rank("replacement", &signals, 10)),
            vec!["app:replacement"]
        );
        // The old indexed entries are gone rather than lingering.
        assert!(provider.rank("settings", &signals, 10).is_empty());
    }
}
