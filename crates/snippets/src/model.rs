//! Snippet domain model, bounds and versioned payloads.
//!
//! A [`Snippet`] is inert user content: a stable identity, a display name, an
//! optional single-token keyword, a body, tags and timestamps. The body is
//! never printed by [`std::fmt::Debug`] or any error message in this crate.
//!
//! Each snippet serializes to a versioned JSON object so the composition layer
//! can store it as a `feature.snippet` generic record. [`Snippet::new`] and
//! [`Snippet::revise`] canonicalise and validate input; [`Snippet::from_payload_json`]
//! revalidates a loaded payload and rejects unknown fields, unknown schema
//! versions, oversized payloads and corrupt JSON.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::SNIPPET_SCHEMA_VERSION;
use crate::error::SnippetError;
use crate::id::SnippetId;

/// Maximum snippet name length in characters.
pub const MAX_NAME_CHARS: usize = 200;
/// Maximum keyword length in characters.
pub const MAX_KEYWORD_CHARS: usize = 64;
/// Maximum snippet body size in bytes.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Maximum number of tags on one snippet.
pub const MAX_TAGS: usize = 32;
/// Maximum tag length in characters.
pub const MAX_TAG_CHARS: usize = 64;
/// Maximum number of snippets in one library.
pub const MAX_SNIPPETS: usize = 1024;
/// Maximum expanded body size in bytes.
pub const MAX_EXPANDED_BYTES: usize = 256 * 1024;
/// Maximum serialized size of one snippet payload in bytes.
pub const MAX_PAYLOAD_BYTES: usize = 256 * 1024;
/// Maximum size of a library import document in bytes.
pub const MAX_IMPORT_BYTES: usize = 64 * 1024 * 1024;

/// A saved snippet.
///
/// Fields are private so every constructor can enforce the documented bounds.
/// Use the accessors; `Snippet` is cheap to clone.
#[derive(Clone, PartialEq, Eq)]
pub struct Snippet {
    id: SnippetId,
    name: String,
    keyword: Option<String>,
    body: String,
    tags: Vec<String>,
    created_at: u64,
    updated_at: u64,
}

impl fmt::Debug for Snippet {
    /// Deliberately excludes the body: snippet bodies are user content and may
    /// contain sensitive text. Only the body length is shown.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Snippet")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("keyword", &self.keyword)
            .field("body_bytes", &self.body.len())
            .field("tags", &self.tags)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl Snippet {
    /// Builds and validates a new snippet.
    ///
    /// Surrounding whitespace is trimmed from the name and keyword; an empty
    /// keyword becomes `None`. Tags are trimmed, empty tags are dropped, tags
    /// that match case-insensitively are deduplicated, and the result is sorted
    /// for deterministic export. The body is kept byte-for-byte.
    pub fn new(
        id: SnippetId,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        created_at: u64,
    ) -> Result<Self, SnippetError> {
        let name = name.into();
        let body = body.into();
        assemble(
            id,
            &name,
            keyword.as_deref(),
            &body,
            canonical_tags(tags)?,
            created_at,
            created_at,
        )
    }

    /// Builds a revised copy with the same identity and creation time.
    ///
    /// `updated_at` is `now.max(created_at)`, so an injected clock that moves
    /// backwards cannot produce an invalid record.
    pub fn revise(
        &self,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = String>,
        now: u64,
    ) -> Result<Self, SnippetError> {
        let name = name.into();
        let body = body.into();
        assemble(
            self.id.clone(),
            &name,
            keyword.as_deref(),
            &body,
            canonical_tags(tags)?,
            self.created_at,
            now.max(self.created_at),
        )
    }

    /// Stable identity. Never derived from display text.
    pub fn id(&self) -> &SnippetId {
        &self.id
    }

    /// Display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Optional single-token trigger keyword.
    pub fn keyword(&self) -> Option<&str> {
        self.keyword.as_deref()
    }

    /// The snippet body exactly as stored.
    pub fn body(&self) -> &str {
        &self.body
    }

    /// Sorted, unique tags.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Creation time, in caller-supplied epoch seconds.
    pub fn created_at(&self) -> u64 {
        self.created_at
    }

    /// Last edit time, in caller-supplied epoch seconds.
    pub fn updated_at(&self) -> u64 {
        self.updated_at
    }

    /// Serializes this snippet as a versioned JSON payload.
    pub fn to_payload_json(&self) -> Result<String, SnippetError> {
        let json = serde_json::to_string(&SnippetPayload::from(self)).map_err(|error| {
            SnippetError::Serialize {
                reason: error.to_string(),
            }
        })?;
        if json.len() > MAX_PAYLOAD_BYTES {
            return Err(SnippetError::PayloadTooLarge {
                limit: MAX_PAYLOAD_BYTES,
            });
        }
        Ok(json)
    }

    /// Parses and fully revalidates a versioned JSON payload.
    ///
    /// Unknown fields, an unknown schema version, oversized input, corrupt JSON
    /// and out-of-range fields are rejected. The method has no side effects, so
    /// a rejected payload cannot partially mutate a library.
    pub fn from_payload_json(json: &str) -> Result<Self, SnippetError> {
        if json.len() > MAX_PAYLOAD_BYTES {
            return Err(SnippetError::PayloadTooLarge {
                limit: MAX_PAYLOAD_BYTES,
            });
        }
        let payload: SnippetPayload =
            serde_json::from_str(json).map_err(|error| SnippetError::PayloadInvalid {
                reason: error.to_string(),
            })?;
        payload.into_snippet()
    }
}

/// Validated constructor shared by creation and payload loading.
fn assemble(
    id: SnippetId,
    name: &str,
    keyword: Option<&str>,
    body: &str,
    tags: Vec<String>,
    created_at: u64,
    updated_at: u64,
) -> Result<Snippet, SnippetError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(SnippetError::EmptyName);
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(SnippetError::NameTooLong {
            limit: MAX_NAME_CHARS,
        });
    }
    if name.chars().any(char::is_control) {
        return Err(SnippetError::ControlInName);
    }

    if body.trim().is_empty() {
        return Err(SnippetError::EmptyBody);
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(SnippetError::BodyTooLong {
            limit: MAX_BODY_BYTES,
        });
    }

    let keyword = match keyword.map(str::trim).filter(|value| !value.is_empty()) {
        Some(keyword) => {
            if keyword.chars().count() > MAX_KEYWORD_CHARS {
                return Err(SnippetError::KeywordTooLong {
                    limit: MAX_KEYWORD_CHARS,
                });
            }
            if keyword.chars().any(char::is_control) {
                return Err(SnippetError::ControlInKeyword);
            }
            if keyword.chars().any(char::is_whitespace) {
                return Err(SnippetError::KeywordHasWhitespace);
            }
            Some(keyword.to_owned())
        }
        None => None,
    };

    if tags.len() > MAX_TAGS {
        return Err(SnippetError::TooManyTags { limit: MAX_TAGS });
    }
    if updated_at < created_at {
        return Err(SnippetError::InvalidTimestampOrder);
    }

    Ok(Snippet {
        id,
        name: name.to_owned(),
        keyword,
        body: body.to_owned(),
        tags,
        created_at,
        updated_at,
    })
}

/// Trims, validates, deduplicates (case-insensitively) and sorts tags.
fn canonical_tags(tags: impl IntoIterator<Item = String>) -> Result<Vec<String>, SnippetError> {
    let mut seen = BTreeSet::new();
    let mut canonical = Vec::new();
    for raw in tags {
        let tag = raw.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().count() > MAX_TAG_CHARS {
            return Err(SnippetError::TagTooLong {
                limit: MAX_TAG_CHARS,
            });
        }
        if tag.chars().any(char::is_control) {
            return Err(SnippetError::ControlInTag);
        }
        if canonical.len() >= MAX_TAGS && !seen.contains(&tag.to_lowercase()) {
            return Err(SnippetError::TooManyTags { limit: MAX_TAGS });
        }
        if seen.insert(tag.to_lowercase()) {
            canonical.push(tag.to_owned());
        }
    }
    canonical.sort_by(|left, right| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left.cmp(right))
    });
    Ok(canonical)
}

/// Wire representation of one snippet. Private on purpose: callers go through
/// [`Snippet::to_payload_json`] / [`Snippet::from_payload_json`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnippetPayload {
    pub(crate) schema_version: u32,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) keyword: Option<String>,
    pub(crate) body: String,
    pub(crate) tags: Vec<String>,
    pub(crate) created_at: u64,
    pub(crate) updated_at: u64,
}

impl From<&Snippet> for SnippetPayload {
    fn from(snippet: &Snippet) -> Self {
        Self {
            schema_version: SNIPPET_SCHEMA_VERSION,
            id: snippet.id.as_str().to_owned(),
            name: snippet.name.clone(),
            keyword: snippet.keyword.clone(),
            body: snippet.body.clone(),
            tags: snippet.tags.clone(),
            created_at: snippet.created_at,
            updated_at: snippet.updated_at,
        }
    }
}

impl SnippetPayload {
    pub(crate) fn into_snippet(self) -> Result<Snippet, SnippetError> {
        if self.schema_version != SNIPPET_SCHEMA_VERSION {
            return Err(SnippetError::UnsupportedSchemaVersion {
                found: self.schema_version,
                supported: SNIPPET_SCHEMA_VERSION,
            });
        }
        let id = SnippetId::parse(&self.id)?;
        assemble(
            id,
            &self.name,
            self.keyword.as_deref(),
            &self.body,
            canonical_tags(self.tags)?,
            self.created_at,
            self.updated_at,
        )
    }
}
