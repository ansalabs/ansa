//! Snippet library, placeholder expansion and checked insertion.
//!
//! Owned by Phase 2 ticket A4. The public surface is filled in by that ticket;
//! insertion must go through [`ansa_clipboard::PasteTarget`] so snippets and
//! clipboard history share one paste transaction.

#![deny(unsafe_op_in_unsafe_fn)]

/// Version of the snippet payload schema.
pub const SNIPPET_SCHEMA_VERSION: u32 = 1;
