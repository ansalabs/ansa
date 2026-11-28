//! Snippet insertion through the shared checked paste transaction.
//!
//! Snippets do not own a paste path. [`paste_snippet`] expands placeholders and
//! then calls [`ansa_clipboard::PasteTarget::paste_text`] exactly once, so the
//! copy-first ordering, target verification, IME/secure-input checks and
//! truthful `Copied` / `Inserted` / `Unverified` outcomes are identical to
//! clipboard history.
//!
//! Expansion happens before the call: if a placeholder is unknown, malformed or
//! unavailable, this function returns an error and no paste or copy is
//! attempted.

use ansa_clipboard::{InsertionConfig, InsertionOutcome, InsertionPolicy, PasteTarget};

use crate::error::SnippetError;
use crate::model::Snippet;
use crate::placeholder::{PlaceholderContext, expand_placeholders};

/// Expands `snippet` and performs one checked paste attempt.
///
/// `policy` and `config` are forwarded unchanged. The returned outcome is the
/// shared transaction's outcome, so `Inserted` is reported only when the
/// transaction observed destination evidence. `CopyOnly` still writes the
/// clipboard outside the launcher's ability to verify, as documented by
/// `ansa-clipboard`.
pub fn paste_snippet(
    paste: &mut dyn PasteTarget,
    snippet: &Snippet,
    context: &PlaceholderContext,
    policy: InsertionPolicy,
    config: InsertionConfig,
) -> Result<InsertionOutcome, SnippetError> {
    let expanded = expand_placeholders(snippet.body(), context)?;
    Ok(paste.paste_text(&expanded, policy, config))
}
