//! In-memory snippet library: CRUD, deterministic search and atomic JSON
//! import/export.
//!
//! The library owns identities. A new snippet gets a 32-hex identity derived
//! from library-controlled seed material (monotonic counter plus the caller's
//! timestamp and content) and that identity never changes afterwards.
//!
//! Keywords are optional but globally unique within one library, compared
//! case-insensitively. The duplicate-keyword policy is checked on create,
//! update and import so a search trigger cannot resolve to two snippets.
//!
//! Import is all-or-nothing: the document and every snippet are validated into
//! a fresh map before the current contents are replaced. A rejected document
//! cannot partially mutate the library.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ansa_search::normalize;
use serde::{Deserialize, Serialize};

use crate::SNIPPET_SCHEMA_VERSION;
use crate::error::SnippetError;
use crate::id::SnippetId;
use crate::model::{MAX_IMPORT_BYTES, MAX_SNIPPETS, Snippet, SnippetPayload};

/// Longest query accepted by [`SnippetLibrary::search`].
pub const MAX_QUERY_CHARS: usize = 128;

/// One ranked search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetMatch<'a> {
    /// The matching snippet.
    pub snippet: &'a Snippet,
    /// Deterministic score; higher is better.
    pub score: u32,
}

/// A set of snippets owned by one user.
#[derive(Debug, Default)]
pub struct SnippetLibrary {
    snippets: BTreeMap<SnippetId, Snippet>,
    next_sequence: u64,
}

impl SnippetLibrary {
    /// Creates an empty library.
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads an exported library document, replacing nothing on failure.
    pub fn from_json(json: &str) -> Result<Self, SnippetError> {
        let mut library = Self::new();
        library.import_json(json)?;
        Ok(library)
    }

    /// Number of snippets.
    pub fn len(&self) -> usize {
        self.snippets.len()
    }

    /// True when the library has no snippets.
    pub fn is_empty(&self) -> bool {
        self.snippets.is_empty()
    }

    /// Looks up a snippet by identity.
    pub fn get(&self, id: &SnippetId) -> Option<&Snippet> {
        self.snippets.get(id)
    }

    /// All snippets ordered by normalized name, then identity.
    pub fn list(&self) -> Vec<&Snippet> {
        let mut snippets: Vec<&Snippet> = self.snippets.values().collect();
        snippets.sort_by(|left, right| {
            normalize(left.name())
                .cmp(&normalize(right.name()))
                .then_with(|| left.id().cmp(right.id()))
        });
        snippets
    }

    /// Iterates over snippets in identity order.
    pub fn iter(&self) -> impl Iterator<Item = &Snippet> {
        self.snippets.values()
    }

    /// Creates a snippet with a library-generated identity.
    pub fn create(
        &mut self,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        now: u64,
    ) -> Result<Snippet, SnippetError> {
        if self.snippets.len() >= MAX_SNIPPETS {
            return Err(SnippetError::LibraryFull {
                limit: MAX_SNIPPETS,
            });
        }
        let name = name.into();
        let body = body.into();
        let id = self.allocate_id(&name, &body, now)?;
        let snippet = Snippet::new(id, name, keyword, body, tags, now)?;
        self.ensure_keyword_available(snippet.keyword(), None)?;
        let id = snippet.id().clone();
        self.snippets.insert(id, snippet.clone());
        Ok(snippet)
    }

    /// Replaces a snippet's editable content, preserving its identity and
    /// creation time.
    pub fn update(
        &mut self,
        id: &SnippetId,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        now: u64,
    ) -> Result<Snippet, SnippetError> {
        let current = self
            .snippets
            .get(id)
            .cloned()
            .ok_or_else(|| SnippetError::NotFound {
                id: id.as_str().to_owned(),
            })?;
        let revised = current.revise(name, keyword, body, tags, now)?;
        self.ensure_keyword_available(revised.keyword(), Some(id))?;
        self.snippets.insert(id.clone(), revised.clone());
        Ok(revised)
    }

    /// Deletes a snippet. Returns `false` when it was not present.
    pub fn delete(&mut self, id: &SnippetId) -> bool {
        self.snippets.remove(id).is_some()
    }

    /// Inserts an already-built snippet, for example one loaded from a
    /// `feature.snippet` record.
    ///
    /// Rejects duplicate identities and duplicate keywords; the library remains
    /// unchanged on error.
    pub fn insert_loaded(&mut self, snippet: Snippet) -> Result<(), SnippetError> {
        if self.snippets.len() >= MAX_SNIPPETS {
            return Err(SnippetError::LibraryFull {
                limit: MAX_SNIPPETS,
            });
        }
        if self.snippets.contains_key(snippet.id()) {
            return Err(SnippetError::DuplicateId {
                id: snippet.id().as_str().to_owned(),
            });
        }
        self.ensure_keyword_available(snippet.keyword(), None)?;
        self.next_sequence = self.next_sequence.max(self.snippets.len() as u64 + 1);
        self.snippets.insert(snippet.id().clone(), snippet);
        Ok(())
    }

    /// Returns the snippet that owns `keyword`, compared case-insensitively.
    pub fn keyword_owner(&self, keyword: &str) -> Option<&Snippet> {
        let key = keyword.trim().to_lowercase();
        self.snippets.values().find(|snippet| {
            snippet
                .keyword()
                .is_some_and(|value| value.to_lowercase() == key)
        })
    }

    /// Deterministic in-memory search.
    ///
    /// Matching is performed on
    /// [`ansa_search::normalize`]-normalized name, keyword, tags and body. The
    /// documented ranking is:
    ///
    /// 1. exact keyword;
    /// 2. exact name;
    /// 3. name prefix;
    /// 4. all query tokens found as word prefixes, scoring name/keyword above
    ///    tags above body.
    ///
    /// Ties break by normalized name and then identity. An empty query returns
    /// every snippet in name/identity order with score 0. The query is bounded
    /// to [`MAX_QUERY_CHARS`]; results are bounded by `limit`.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SnippetMatch<'_>> {
        if limit == 0 {
            return Vec::new();
        }
        let bounded: String = query.chars().take(MAX_QUERY_CHARS).collect();
        let normalized_query = normalize(&bounded);
        let query_tokens: Vec<&str> = normalized_query.split_whitespace().collect();

        let mut hits: Vec<(u32, String, &Snippet)> = Vec::new();
        for snippet in self.snippets.values() {
            if let Some(score) = score_snippet(snippet, &normalized_query, &query_tokens) {
                hits.push((score, normalize(snippet.name()), snippet));
            }
        }
        hits.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(&right.1))
                .then_with(|| left.2.id().cmp(right.2.id()))
        });
        hits.truncate(limit);
        hits.into_iter()
            .map(|(score, _, snippet)| SnippetMatch { snippet, score })
            .collect()
    }

    /// Serializes every snippet into one versioned JSON document.
    ///
    /// Snippets are ordered by identity. The output is rejected rather than
    /// truncated if it would exceed [`MAX_IMPORT_BYTES`], because a document
    /// this crate produces should always be importable by this crate.
    pub fn export_json(&self) -> Result<String, SnippetError> {
        let document = LibraryPayload {
            schema_version: SNIPPET_SCHEMA_VERSION,
            snippets: self.snippets.values().map(SnippetPayload::from).collect(),
        };
        let json = serde_json::to_string(&document).map_err(|error| SnippetError::Serialize {
            reason: error.to_string(),
        })?;
        if json.len() > MAX_IMPORT_BYTES {
            return Err(SnippetError::ImportTooLarge {
                limit: MAX_IMPORT_BYTES,
            });
        }
        Ok(json)
    }

    /// Replaces the library from a versioned JSON document.
    ///
    /// The whole document is validated first: unknown fields, an unknown schema
    /// version, oversized input, duplicate identities, duplicate keywords and
    /// invalid snippets all reject the import without mutation. Returns the
    /// number of imported snippets.
    pub fn import_json(&mut self, json: &str) -> Result<usize, SnippetError> {
        if json.len() > MAX_IMPORT_BYTES {
            return Err(SnippetError::ImportTooLarge {
                limit: MAX_IMPORT_BYTES,
            });
        }
        let document: LibraryPayload =
            serde_json::from_str(json).map_err(|error| SnippetError::ImportInvalid {
                reason: error.to_string(),
            })?;
        if document.schema_version != SNIPPET_SCHEMA_VERSION {
            return Err(SnippetError::UnsupportedSchemaVersion {
                found: document.schema_version,
                supported: SNIPPET_SCHEMA_VERSION,
            });
        }
        if document.snippets.len() > MAX_SNIPPETS {
            return Err(SnippetError::ImportInvalid {
                reason: format!(
                    "document has {} snippets; the limit is {MAX_SNIPPETS}",
                    document.snippets.len()
                ),
            });
        }

        let mut snippets = BTreeMap::new();
        let mut keywords = BTreeSet::new();
        for (index, item) in document.snippets.into_iter().enumerate() {
            let snippet = item
                .into_snippet()
                .map_err(|error| SnippetError::ImportInvalid {
                    reason: format!("item {index}: {error}"),
                })?;
            if snippets.contains_key(snippet.id()) {
                return Err(SnippetError::ImportInvalid {
                    reason: format!("item {index}: duplicate snippet id {}", snippet.id()),
                });
            }
            if let Some(keyword) = snippet.keyword() {
                let key = keyword.to_lowercase();
                if !keywords.insert(key.clone()) {
                    return Err(SnippetError::ImportInvalid {
                        reason: format!("item {index}: duplicate keyword {key:?}"),
                    });
                }
            }
            snippets.insert(snippet.id().clone(), snippet);
        }

        self.next_sequence = snippets.len() as u64 + 1;
        self.snippets = snippets;
        Ok(self.snippets.len())
    }

    fn ensure_keyword_available(
        &self,
        keyword: Option<&str>,
        except: Option<&SnippetId>,
    ) -> Result<(), SnippetError> {
        let Some(keyword) = keyword else {
            return Ok(());
        };
        let key = keyword.to_lowercase();
        for (id, snippet) in &self.snippets {
            if except.is_some_and(|skip| skip == id) {
                continue;
            }
            if snippet
                .keyword()
                .is_some_and(|value| value.to_lowercase() == key)
            {
                return Err(SnippetError::DuplicateKeyword { keyword: key });
            }
        }
        Ok(())
    }

    fn allocate_id(&mut self, name: &str, body: &str, now: u64) -> Result<SnippetId, SnippetError> {
        // Bounded retry: FNV-1a is deterministic, so a collision is only
        // realistic if a caller injects the same timestamp and content twice.
        for _ in 0..64 {
            self.next_sequence = self.next_sequence.wrapping_add(1);
            let seed = format!(
                "ansa-snippet:{}:{}:{}:{}",
                now, self.next_sequence, name, body
            );
            let id = SnippetId::generate(&seed);
            if !self.snippets.contains_key(&id) {
                return Ok(id);
            }
        }
        Err(SnippetError::InvalidId {
            reason: "could not generate a unique snippet identity".to_owned(),
        })
    }
}

fn score_snippet(snippet: &Snippet, query: &str, query_tokens: &[&str]) -> Option<u32> {
    if query.is_empty() {
        return Some(0);
    }
    let name = normalize(snippet.name());
    let keyword = snippet.keyword().map(normalize).unwrap_or_default();
    if !keyword.is_empty() && keyword == query {
        return Some(1000);
    }
    if name == query {
        return Some(900);
    }
    if name.starts_with(query) {
        return Some(800);
    }

    let tags: Vec<String> = snippet.tags().iter().map(|tag| normalize(tag)).collect();
    let body = normalize(snippet.body());
    let mut score = 0_u32;
    for token in query_tokens {
        let in_name = contains_word(&name, token);
        let in_keyword = contains_word(&keyword, token);
        let in_tags = tags.iter().any(|tag| contains_word(tag, token));
        let in_body = contains_word(&body, token);
        if !(in_name || in_keyword || in_tags || in_body) {
            return None;
        }
        score = score.saturating_add(if in_name || in_keyword {
            20
        } else if in_tags {
            10
        } else {
            1
        });
    }
    (score > 0).then_some(score)
}

fn contains_word(value: &str, token: &str) -> bool {
    value.split_whitespace().any(|word| word.starts_with(token))
}

/// Wire document for library import/export.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryPayload {
    schema_version: u32,
    snippets: Vec<SnippetPayload>,
}

impl fmt::Display for SnippetLibrary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} snippet(s)", self.snippets.len())
    }
}
