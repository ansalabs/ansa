//! Typed errors for the snippet library, placeholder expansion and insertion.
//!
//! Display text is safe for a status line and never contains a full snippet
//! body or clipboard text. Placeholder errors echo a bounded excerpt of the
//! token the user typed.

use std::fmt;

/// Everything that can go wrong in this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetError {
    /// A snippet name was empty after trimming.
    EmptyName,
    /// A snippet name exceeded [`crate::MAX_NAME_CHARS`].
    NameTooLong {
        /// Character limit.
        limit: usize,
    },
    /// A snippet name contained a control character.
    ControlInName,
    /// A snippet body was empty after trimming.
    EmptyBody,
    /// A snippet body exceeded [`crate::MAX_BODY_BYTES`].
    BodyTooLong {
        /// Byte limit.
        limit: usize,
    },
    /// A keyword exceeded [`crate::MAX_KEYWORD_CHARS`].
    KeywordTooLong {
        /// Character limit.
        limit: usize,
    },
    /// A keyword contained whitespace. Keywords are single trigger tokens.
    KeywordHasWhitespace,
    /// A keyword contained a control character.
    ControlInKeyword,
    /// A snippet had more than [`crate::MAX_TAGS`] tags.
    TooManyTags {
        /// Tag limit.
        limit: usize,
    },
    /// One tag exceeded [`crate::MAX_TAG_CHARS`].
    TagTooLong {
        /// Character limit.
        limit: usize,
    },
    /// One tag contained a control character.
    ControlInTag,
    /// `updated_at` was older than `created_at`.
    InvalidTimestampOrder,
    /// A snippet identity was not 32 lowercase hexadecimal digits.
    InvalidId {
        /// Why parsing failed.
        reason: String,
    },
    /// A snippet with this identity is already present.
    DuplicateId {
        /// The duplicate identity.
        id: String,
    },
    /// Another snippet already owns this normalized keyword.
    DuplicateKeyword {
        /// The duplicate keyword, as normalized.
        keyword: String,
    },
    /// The library is at [`crate::MAX_SNIPPETS`].
    LibraryFull {
        /// Capacity limit.
        limit: usize,
    },
    /// A referenced snippet is not in the library.
    NotFound {
        /// The requested identity.
        id: String,
    },
    /// A serialized snippet payload exceeded [`crate::MAX_PAYLOAD_BYTES`].
    PayloadTooLarge {
        /// Byte limit.
        limit: usize,
    },
    /// A snippet payload was not valid versioned JSON.
    PayloadInvalid {
        /// Parser or validation reason. Never includes the body.
        reason: String,
    },
    /// A payload declared an unsupported schema version.
    UnsupportedSchemaVersion {
        /// Version found in the payload.
        found: u32,
        /// Version supported by this build.
        supported: u32,
    },
    /// An import document exceeded [`crate::MAX_IMPORT_BYTES`].
    ImportTooLarge {
        /// Byte limit.
        limit: usize,
    },
    /// An import document failed validation as a whole.
    ImportInvalid {
        /// Actionable reason, including the item index where known.
        reason: String,
    },
    /// Serialization unexpectedly failed.
    Serialize {
        /// Underlying reason.
        reason: String,
    },
    /// `{clipboard}` was requested but the caller supplied no clipboard text.
    ClipboardUnavailable,
    /// A placeholder name is not in the documented set.
    UnknownPlaceholder {
        /// The offending token, including braces.
        token: String,
    },
    /// A brace sequence was not a valid placeholder and was not escaped.
    MalformedPlaceholder {
        /// Bounded excerpt of the offending token.
        token: String,
    },
    /// The expanded body exceeded [`crate::MAX_EXPANDED_BYTES`].
    ExpansionTooLarge {
        /// Byte limit.
        limit: usize,
    },
}

impl fmt::Display for SnippetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => formatter.write_str("a snippet name is required"),
            Self::NameTooLong { limit } => {
                write!(formatter, "snippet name is longer than {limit} characters")
            }
            Self::ControlInName => {
                formatter.write_str("snippet name must not contain control characters")
            }
            Self::EmptyBody => formatter.write_str("a snippet body is required"),
            Self::BodyTooLong { limit } => {
                write!(formatter, "snippet body is larger than {limit} bytes")
            }
            Self::KeywordTooLong { limit } => {
                write!(
                    formatter,
                    "snippet keyword is longer than {limit} characters"
                )
            }
            Self::KeywordHasWhitespace => {
                formatter.write_str("a snippet keyword must be a single token without whitespace")
            }
            Self::ControlInKeyword => {
                formatter.write_str("snippet keyword must not contain control characters")
            }
            Self::TooManyTags { limit } => {
                write!(formatter, "a snippet has more than {limit} tags")
            }
            Self::TagTooLong { limit } => {
                write!(formatter, "snippet tag is longer than {limit} characters")
            }
            Self::ControlInTag => {
                formatter.write_str("snippet tag must not contain control characters")
            }
            Self::InvalidTimestampOrder => {
                formatter.write_str("snippet updated_at is older than created_at")
            }
            Self::InvalidId { reason } => write!(formatter, "invalid snippet id: {reason}"),
            Self::DuplicateId { id } => write!(formatter, "snippet id {id} already exists"),
            Self::DuplicateKeyword { keyword } => {
                write!(formatter, "snippet keyword {keyword:?} is already in use")
            }
            Self::LibraryFull { limit } => {
                write!(formatter, "the snippet library is full ({limit} snippets)")
            }
            Self::NotFound { id } => write!(formatter, "snippet {id} was not found"),
            Self::PayloadTooLarge { limit } => {
                write!(formatter, "snippet payload is larger than {limit} bytes")
            }
            Self::PayloadInvalid { reason } => {
                write!(formatter, "invalid snippet payload: {reason}")
            }
            Self::UnsupportedSchemaVersion { found, supported } => write!(
                formatter,
                "unsupported snippet schema version {found}; this build supports {supported}"
            ),
            Self::ImportTooLarge { limit } => {
                write!(formatter, "snippet import is larger than {limit} bytes")
            }
            Self::ImportInvalid { reason } => {
                write!(formatter, "invalid snippet import: {reason}")
            }
            Self::Serialize { reason } => {
                write!(formatter, "could not serialize snippets: {reason}")
            }
            Self::ClipboardUnavailable => formatter.write_str(
                "the {clipboard} placeholder needs clipboard text, but none was supplied",
            ),
            Self::UnknownPlaceholder { token } => {
                write!(formatter, "unknown snippet placeholder {token}")
            }
            Self::MalformedPlaceholder { token } => {
                write!(formatter, "malformed snippet placeholder {token}")
            }
            Self::ExpansionTooLarge { limit } => {
                write!(formatter, "expanded snippet is larger than {limit} bytes")
            }
        }
    }
}

impl std::error::Error for SnippetError {}
