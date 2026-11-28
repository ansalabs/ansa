//! Local script library and supervised execution.
//!
//! Owned by Phase 2 ticket A5. Execution streams bounded stdout/stderr and
//! cancellation must terminate the whole process tree, not only the direct
//! child.

#![deny(unsafe_op_in_unsafe_fn)]

/// Version of the script payload schema.
pub const SCRIPT_SCHEMA_VERSION: u32 = 1;
