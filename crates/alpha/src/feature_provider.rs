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
            })
            .collect()
    }
}
