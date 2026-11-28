//! Platform insertion host used by clipboard history and snippets.
//!
//! Owned by Phase 2 ticket A3. The clipboard crate owns the checked
//! transaction ([`ansa_clipboard::execute_insertion`]); this module supplies the
//! native clipboard/target/input operations for the current desktop.
