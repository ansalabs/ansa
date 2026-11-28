//! Local script library and supervised process-tree execution.
//!
//! Owned by Phase 2 ticket A5. This crate provides a bounded, in-memory script
//! model and a runner that starts programs directly, streams line-oriented
//! output through a bounded channel, and cancels the whole process tree.
//!
//! # Trust boundary
//!
//! Scripts are **user-approved local code**. They run with the user's own OS
//! privileges and are **not sandboxed**: a script can read and write files,
//! start processes, use the network and inspect anything the launcher user can.
//! The runner removes shell interpolation by executing the program and argument
//! vector directly, and it replaces the inherited environment with a small
//! allowlist, but those are correctness and hygiene measures, not a security
//! boundary.
//!
//! Cancellation is best-effort. Windows uses a Job Object and Unix uses a
//! process group, with documented fallbacks. Processes that deliberately escape
//! that containment (detached daemons, breakaway processes) may survive and can
//! also keep inherited output pipes open. Reader threads therefore detach after
//! a bounded wait; this is reported through [`KillPath`] and a runner `Error`
//! event rather than hidden.
//!
//! Script payloads and environment values are **not encrypted at rest yet**.
//! The library payload is versioned JSON with a fixed schema version, but it is
//! plaintext. Do not use script environment variables as a long-lived secret
//! store; the Phase 0 vault remains the secret path once an encrypted feature
//! payload layer exists.

#![deny(unsafe_op_in_unsafe_fn)]

mod error;
mod library;
mod model;
mod runner;

pub use error::ScriptError;
pub use library::{MAX_SEARCH_RESULTS, ScriptLibrary, ScriptMatch};
pub use model::{
    MAX_ARG_BYTES, MAX_ARGS, MAX_CWD_BYTES, MAX_DESCRIPTION_CHARS, MAX_ENV_ENTRIES,
    MAX_ENV_KEY_BYTES, MAX_ENV_VALUE_BYTES, MAX_ID_BYTES, MAX_KEYWORD_CHARS,
    MAX_LIBRARY_PAYLOAD_BYTES, MAX_NAME_CHARS, MAX_PROGRAM_BYTES, MAX_QUERY_CHARS,
    MAX_SCRIPT_PAYLOAD_BYTES, MAX_SCRIPTS, MAX_TOTAL_ARG_BYTES, MAX_TOTAL_ENV_BYTES, Script,
    ScriptId,
};
pub use runner::{
    CancelReport, DEFAULT_EVENT_CAPACITY, DEFAULT_MAX_CONCURRENT_RUNS, KillPath,
    MAX_CONCURRENT_RUNS_LIMIT, MAX_EVENT_CAPACITY, MAX_LINE_BYTES, RunId, ScriptEvent,
    ScriptRunner, base_environment_allowlist,
};

/// Version of the script payload schema.
pub const SCRIPT_SCHEMA_VERSION: u32 = 1;
