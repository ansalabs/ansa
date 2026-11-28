//! Snippet library, deterministic placeholder expansion and checked insertion.
//!
//! This crate owns:
//!
//! * [`Snippet`] — a bounded, validated piece of user text with a stable
//!   32-hex identity, an optional single-token keyword, tags and timestamps.
//! * [`SnippetLibrary`] — in-memory CRUD, duplicate-keyword policy,
//!   deterministic search and atomic versioned JSON import/export.
//! * [`PlaceholderContext`] / [`expand_placeholders`] — deterministic expansion
//!   of the documented `{date}`, `{time}`, `{datetime}`, `{clipboard}` and
//!   `{uuid}` placeholders from injected inputs.
//! * [`paste_snippet`] — expansion followed by one call to the shared
//!   [`ansa_clipboard::PasteTarget`] transaction. There is no second paste path.
//!
//! # Persistence contract (A0)
//!
//! Each snippet serializes with [`Snippet::to_payload_json`] and is validated
//! again with [`Snippet::from_payload_json`]. The payload carries
//! [`SNIPPET_SCHEMA_VERSION`]. Use the identity's 32-hex string as the local id
//! of a `feature.snippet` generic record (`feature.snippet:<32 hex>`). A whole
//! library can also be exported with [`SnippetLibrary::export_json`] and
//! imported atomically with [`SnippetLibrary::import_json`].
//!
//! # Security boundary
//!
//! * Snippet bodies, names, keywords and tags are **user content**. Treat them
//!   as untrusted display text: render them inertly and do not execute them.
//! * Generic records are **unencrypted** until the encrypted-record layer
//!   exists. A0 must not persist secrets (passwords, tokens, private keys) in a
//!   `feature.snippet` payload. Use the vault for secret values.
//! * `{clipboard}` text is supplied by the caller at expansion time. The
//!   snippet itself stores only the placeholder token, never the clipboard
//!   content, and this crate does not read the system clipboard.
//! * [`std::fmt::Debug`] for [`Snippet`] and [`PlaceholderContext`] omits the
//!   body and the clipboard text. Errors never contain a full snippet body; a
//!   malformed-placeholder error echoes only a bounded token excerpt.
//!
//! # What the tests prove, and what they do not
//!
//! Proven by unit tests:
//!
//! * CRUD, validation limits, duplicate-keyword policy, bounded library size;
//! * payload and library round-trips, and rejection of unknown fields, unknown
//!   schema versions, oversize and corrupt input without partial mutation;
//! * every placeholder, escaping, unknown/malformed tokens, missing clipboard
//!   text, deterministic date/time at fixed epochs and the expanded-size bound;
//! * insertion calls the supplied [`ansa_clipboard::PasteTarget`] exactly once,
//!   forwards policy/config unchanged, preserves the transaction's truthful
//!   outcome, and performs no call at all when expansion fails.
//!
//! **Not** proven here:
//!
//! * No real UI or OS paste acceptance is exercised. Automatic insertion is
//!   verified only against a fake `PasteTarget`; a production
//!   `ansa_clipboard::InsertionHost` and destination evidence remain the
//!   clipboard crate's responsibility.
//! * No storage, encryption or vault integration is implemented or tested in
//!   this crate; A0 owns record persistence.
//! * Search quality beyond the documented deterministic tiers is not claimed.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]

mod error;
mod id;
mod insertion;
mod library;
mod model;
mod placeholder;

#[cfg(test)]
mod tests;

pub use error::SnippetError;
pub use id::SnippetId;
pub use insertion::paste_snippet;
pub use library::{MAX_QUERY_CHARS, SnippetLibrary, SnippetMatch};
pub use model::{
    MAX_BODY_BYTES, MAX_EXPANDED_BYTES, MAX_IMPORT_BYTES, MAX_KEYWORD_CHARS, MAX_NAME_CHARS,
    MAX_PAYLOAD_BYTES, MAX_SNIPPETS, MAX_TAG_CHARS, MAX_TAGS, Snippet,
};
pub use placeholder::{PLACEHOLDER_NAMES, PlaceholderContext, expand_placeholders};

/// Version of the snippet payload and library schema.
///
/// A payload that declares any other version is rejected. Changing the JSON
/// shape requires a new version and an explicit migration; this build accepts
/// only version 1.
pub const SNIPPET_SCHEMA_VERSION: u32 = 1;
