//! Deterministic placeholder expansion.
//!
//! # Supported placeholders
//!
//! | Token | Replacement |
//! |---|---|
//! | `{date}` | UTC civil date, `YYYY-MM-DD` |
//! | `{time}` | UTC time, `HH:MM:SS` |
//! | `{datetime}` | UTC date and time, `YYYY-MM-DD HH:MM:SS` |
//! | `{clipboard}` | Caller-supplied clipboard text from [`PlaceholderContext`] |
//! | `{uuid}` | Caller-supplied UUID, or a deterministic UUID-shaped value |
//!
//! Date and time come from [`PlaceholderContext::epoch_seconds`] interpreted as
//! seconds since the Unix epoch in UTC. The civil-date conversion is implemented
//! here (Howard Hinnant's algorithm) so no clock, timezone, `chrono` or `time`
//! dependency is involved and tests are deterministic.
//!
//! # Errors
//!
//! * An unknown name is [`SnippetError::UnknownPlaceholder`] and echoes the
//!   offending token, for example `{today}`.
//! * A brace sequence that is not a well-formed placeholder is
//!   [`SnippetError::MalformedPlaceholder`].
//! * `{clipboard}` with no supplied text is [`SnippetError::ClipboardUnavailable`],
//!   never an empty substitution.
//! * Output larger than [`crate::MAX_EXPANDED_BYTES`] is
//!   [`SnippetError::ExpansionTooLarge`].
//!
//! Nothing is emitted silently: expansion either returns a fully substituted
//! body or an error.
//!
//! # Escaping
//!
//! `{{` emits a literal `{` and `}}` emits a literal `}`. A single unmatched
//! `}` is an error so a typo cannot silently reach the clipboard. Examples:
//!
//! ```text
//! "{{date}}" -> "{date}"
//! "{{"       -> "{"
//! "}}"       -> "}"
//! "}"        -> error
//! ```

use std::fmt;

use crate::MAX_EXPANDED_BYTES;
use crate::error::SnippetError;
use crate::id::fnv1a_128_hex;

/// Every placeholder name accepted by [`expand_placeholders`].
pub const PLACEHOLDER_NAMES: [&str; 5] = ["date", "time", "datetime", "clipboard", "uuid"];

/// Longest placeholder name considered before reporting a malformed token.
const MAX_PLACEHOLDER_NAME_CHARS: usize = 64;

/// Longest excerpt of an offending token echoed in an error.
const MAX_TOKEN_EXCERPT_CHARS: usize = 32;

/// Inputs for placeholder expansion.
///
/// The context is owned by the caller and carries no clock and no global state.
/// [`fmt::Debug`] deliberately hides clipboard text.
#[derive(Clone, PartialEq, Eq)]
pub struct PlaceholderContext {
    epoch_seconds: u64,
    clipboard: Option<String>,
    uuid: Option<String>,
}

impl fmt::Debug for PlaceholderContext {
    /// Clipboard text is user content, so only its presence and byte length are
    /// shown.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlaceholderContext")
            .field("epoch_seconds", &self.epoch_seconds)
            .field(
                "clipboard_bytes",
                &self.clipboard.as_ref().map(std::string::String::len),
            )
            .field("uuid_supplied", &self.uuid.is_some())
            .finish()
    }
}

impl PlaceholderContext {
    /// Creates a context at `epoch_seconds` since the Unix epoch (UTC), with no
    /// clipboard text and no supplied UUID.
    pub fn new(epoch_seconds: u64) -> Self {
        Self {
            epoch_seconds,
            clipboard: None,
            uuid: None,
        }
    }

    /// Supplies the text substituted for `{clipboard}`.
    pub fn with_clipboard_text(mut self, text: impl Into<String>) -> Self {
        self.clipboard = Some(text.into());
        self
    }

    /// Supplies the value substituted for `{uuid}`.
    ///
    /// An empty or whitespace-only value is treated as absent. This crate does
    /// not validate RFC 4122 shape; the caller owns the value.
    pub fn with_uuid(mut self, uuid: impl Into<String>) -> Self {
        let uuid = uuid.into();
        let uuid = uuid.trim();
        self.uuid = if uuid.is_empty() {
            None
        } else {
            Some(uuid.to_owned())
        };
        self
    }

    /// The injected clock value, in seconds since the Unix epoch (UTC).
    pub fn epoch_seconds(&self) -> u64 {
        self.epoch_seconds
    }

    /// Caller-supplied clipboard text, if any.
    pub fn clipboard_text(&self) -> Option<&str> {
        self.clipboard.as_deref()
    }

    /// UTC civil date as `YYYY-MM-DD`.
    pub fn date(&self) -> String {
        let (year, month, day) = civil_from_epoch(self.epoch_seconds);
        format!("{year:04}-{month:02}-{day:02}")
    }

    /// UTC time as `HH:MM:SS`.
    pub fn time(&self) -> String {
        let (hour, minute, second) = time_of_day(self.epoch_seconds);
        format!("{hour:02}:{minute:02}:{second:02}")
    }

    /// UTC date and time as `YYYY-MM-DD HH:MM:SS`.
    pub fn datetime(&self) -> String {
        format!("{} {}", self.date(), self.time())
    }

    /// The supplied UUID, or a deterministic UUID-shaped value derived from
    /// [`PlaceholderContext::epoch_seconds`].
    ///
    /// The derived value is stable for one context and has the version-4 shape,
    /// but it is **not** random or cryptographically unique. Callers that need a
    /// distinct UUID per insertion must supply one with
    /// [`PlaceholderContext::with_uuid`].
    pub fn uuid(&self) -> String {
        match &self.uuid {
            Some(uuid) => uuid.clone(),
            None => deterministic_uuid(self.epoch_seconds),
        }
    }
}

/// Expands every supported placeholder in `body`.
///
/// The body is user content. `{clipboard}` is substituted only from
/// `context`; this function never reads the system clipboard, the clock or the
/// filesystem.
pub fn expand_placeholders(
    body: &str,
    context: &PlaceholderContext,
) -> Result<String, SnippetError> {
    let mut output = String::with_capacity(body.len());
    let mut characters = body.char_indices().peekable();

    while let Some((start, character)) = characters.next() {
        match character {
            '{' => {
                if matches!(characters.peek(), Some((_, '{'))) {
                    characters.next();
                    output.push('{');
                    continue;
                }
                let mut name = String::new();
                let mut closed = false;
                for (_, inner) in characters.by_ref() {
                    if inner == '}' {
                        closed = true;
                        break;
                    }
                    if inner == '{' || name.chars().count() >= MAX_PLACEHOLDER_NAME_CHARS {
                        return Err(SnippetError::MalformedPlaceholder {
                            token: excerpt(&body[start..]),
                        });
                    }
                    name.push(inner);
                }
                if !closed {
                    return Err(SnippetError::MalformedPlaceholder {
                        token: excerpt(&body[start..]),
                    });
                }
                let replacement = replacement_for(&name, context)?;
                if output.len().saturating_add(replacement.len()) > MAX_EXPANDED_BYTES {
                    return Err(SnippetError::ExpansionTooLarge {
                        limit: MAX_EXPANDED_BYTES,
                    });
                }
                output.push_str(&replacement);
            }
            '}' => {
                if matches!(characters.peek(), Some((_, '}'))) {
                    characters.next();
                    output.push('}');
                } else {
                    return Err(SnippetError::MalformedPlaceholder {
                        token: "}".to_owned(),
                    });
                }
            }
            _ => output.push(character),
        }
        if output.len() > MAX_EXPANDED_BYTES {
            return Err(SnippetError::ExpansionTooLarge {
                limit: MAX_EXPANDED_BYTES,
            });
        }
    }

    Ok(output)
}

fn replacement_for(name: &str, context: &PlaceholderContext) -> Result<String, SnippetError> {
    match name {
        "date" => Ok(context.date()),
        "time" => Ok(context.time()),
        "datetime" => Ok(context.datetime()),
        "clipboard" => context
            .clipboard_text()
            .map(str::to_owned)
            .ok_or(SnippetError::ClipboardUnavailable),
        "uuid" => Ok(context.uuid()),
        _ => Err(SnippetError::UnknownPlaceholder {
            token: format!("{{{name}}}"),
        }),
    }
}

fn excerpt(value: &str) -> String {
    let mut excerpt: String = value
        .chars()
        .take(MAX_TOKEN_EXCERPT_CHARS)
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if value.chars().count() > MAX_TOKEN_EXCERPT_CHARS {
        excerpt.push('…');
    }
    excerpt
}

/// Converts seconds since the Unix epoch to a UTC civil date.
///
/// Implements Howard Hinnant's `civil_from_days`; valid for every `u64` input.
pub(crate) fn civil_from_epoch(epoch_seconds: u64) -> (i64, u32, u32) {
    let days = i64::try_from(epoch_seconds / 86_400).unwrap_or(i64::MAX);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097; // [0, 146096]
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

fn time_of_day(epoch_seconds: u64) -> (u64, u64, u64) {
    let seconds = epoch_seconds % 86_400;
    (seconds / 3_600, (seconds % 3_600) / 60, seconds % 60)
}

/// UUID-shaped deterministic value derived from the injected epoch.
///
/// Not random: documented as a stable helper so `{uuid}` never depends on an
/// external crate or entropy source.
fn deterministic_uuid(epoch_seconds: u64) -> String {
    let seed = format!("ansa-snippet-uuid:{epoch_seconds}");
    let mut hex = fnv1a_128_hex(seed.as_bytes());
    // Force RFC 4122 version 4 and variant bits so the value parses as a UUID.
    hex.replace_range(12..13, "4");
    let variant = match hex.as_bytes()[16] {
        b'0'..=b'3' => '8',
        b'4'..=b'7' => '9',
        b'8'..=b'b' => 'a',
        _ => 'b',
    };
    hex.replace_range(16..17, &variant.to_string());
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}
