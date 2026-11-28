//! Errors returned by the script library and supervised runner.
//!
//! Error values never carry argument vectors or environment values. They name
//! the rejected field and a static reason instead, so they are safe to log and
//! display.

use std::fmt;

/// A script library, validation or execution failure.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScriptError {
    /// A bounded text field was empty, oversized or contained a forbidden
    /// character.
    InvalidField {
        /// Field name, for example `"program"` or `"env"`.
        field: &'static str,
        /// Short, non-sensitive reason.
        reason: &'static str,
    },
    /// A library insert used an identifier that already exists.
    DuplicateScript {
        /// The duplicated local identifier (never an argument or env value).
        id: String,
    },
    /// The in-memory library reached its entry ceiling.
    LibraryFull {
        /// Maximum accepted scripts.
        limit: usize,
    },
    /// A JSON payload exceeded the bounded read/write size.
    PayloadTooLarge {
        /// Observed payload bytes.
        bytes: usize,
        /// Maximum accepted payload bytes.
        limit: usize,
    },
    /// A payload declared an unsupported schema version.
    UnsupportedVersion {
        /// Version found in the payload.
        found: u32,
        /// Version this build writes and accepts.
        expected: u32,
    },
    /// A payload was not valid for the documented schema.
    CorruptPayload {
        /// Short, non-sensitive reason.
        reason: &'static str,
    },
    /// The OS refused to spawn the program.
    SpawnFailed {
        /// The user-supplied program path/name (not its arguments).
        program: String,
        /// OS error text.
        message: String,
    },
    /// The runner already has the maximum number of supervised runs.
    RunnerCapacity {
        /// Maximum concurrent runs.
        limit: usize,
    },
    /// A cancelled run did not report completion within the bounded wait.
    CancelTimeout {
        /// Identifier of the run that timed out.
        run: u64,
    },
    /// An internal invariant failed. This is a bug, not user input.
    Internal {
        /// Short, non-sensitive reason.
        reason: &'static str,
    },
}

impl fmt::Display for ScriptError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField { field, reason } => {
                write!(formatter, "invalid script {field}: {reason}")
            }
            Self::DuplicateScript { id } => {
                write!(formatter, "script id {id:?} already exists")
            }
            Self::LibraryFull { limit } => {
                write!(
                    formatter,
                    "script library is full ({limit} scripts maximum)"
                )
            }
            Self::PayloadTooLarge { bytes, limit } => {
                write!(
                    formatter,
                    "script payload is {bytes} bytes, limit is {limit}"
                )
            }
            Self::UnsupportedVersion { found, expected } => write!(
                formatter,
                "script payload schema version {found} is not supported (expected {expected})"
            ),
            Self::CorruptPayload { reason } => {
                write!(formatter, "script payload is invalid: {reason}")
            }
            Self::SpawnFailed { program, message } => {
                write!(
                    formatter,
                    "failed to start script program {program:?}: {message}"
                )
            }
            Self::RunnerCapacity { limit } => {
                write!(
                    formatter,
                    "script runner is busy ({limit} concurrent runs maximum)"
                )
            }
            Self::CancelTimeout { run } => {
                write!(
                    formatter,
                    "script run {run} did not stop within the bounded wait"
                )
            }
            Self::Internal { reason } => write!(formatter, "internal script error: {reason}"),
        }
    }
}

impl std::error::Error for ScriptError {}
