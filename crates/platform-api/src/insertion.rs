//! Platform insertion host used by clipboard history and snippets.
//!
//! Owned by Phase 2 ticket A3. The clipboard crate owns the checked
//! transaction ([`ansa_clipboard::execute_insertion`]); this module supplies the
//! native clipboard/target/input operations for the current desktop.
//!
//! # What each platform provides
//!
//! * **Windows:** a real `CF_UNICODETEXT` writer with bounded size and busy
//!   retry, clipboard sequence/owner observation, target process/window
//!   identity, best-effort integrity permission, secure-desktop and IME checks,
//!   verified foreground requests and a checked `Ctrl+V` injection. It never
//!   claims destination evidence, so automatic insertion is `Unverified`.
//! * **macOS/Linux:** no reviewed clipboard-write or input-injection path is
//!   wired here. [`system_insertion_host`] returns an explicit unsupported host:
//!   `write_clipboard` and `send_paste` return `Unsupported`, and no insertion
//!   outcome can claim success.
//!
//! # Integration
//!
//! Capture the target before showing the launcher, then keep the returned
//! [`InsertionTarget`] with the invocation generation:
//!
//! ```no_run
//! use ansa_platform_api::insertion::{capture_insertion_target, system_insertion_host};
//!
//! let target = capture_insertion_target(None, 1);
//! let mut host = system_insertion_host();
//! if let Some(target) = target {
//!     let mut paste = ansa_clipboard::TransactionPaste::new(host.as_mut(), &target);
//!     let _ = paste;
//! }
//! ```
//!
//! The process creation time is the Windows FILETIME value (100 ns units since
//! 1601) returned by `capture_foreground_target`; it is compared again by the
//! checked transaction to detect pid reuse.

use ansa_clipboard::{InsertionHost, InsertionTarget};

pub use ansa_clipboard::{
    ClipboardContent, ClipboardOwner, FocusOutcome, HostFailure, InsertionConfig,
    InsertionEvidence, InsertionOutcome, InsertionPolicy, ObservedTarget, PasteAttempt,
    PasteTarget, TargetIssue, TargetPermission, TransactionPaste,
};

/// Return the production insertion host for the current desktop.
///
/// On Windows this is a working clipboard-write and checked-paste host. On
/// macOS and Linux it is an explicit unsupported host; callers should offer
/// copy-only behavior that the platform implements elsewhere rather than
/// claiming insertion.
#[must_use]
pub fn system_insertion_host() -> Box<dyn InsertionHost> {
    #[cfg(windows)]
    {
        ansa_platform_windows::system_insertion_host()
    }
    #[cfg(not(windows))]
    {
        Box::new(UnsupportedInsertionHost)
    }
}

/// Capture the current foreground window as an insertion target.
///
/// Call this before showing the launcher. `excluded_window` should be the
/// launcher's own HWND when one exists, so it cannot capture itself.
/// `generation` is the caller's invocation counter and is passed through to the
/// checked transaction unchanged.
///
/// On macOS and Linux there is no reviewed target-capture path in this slice,
/// so the result is `None`. Windows returns `None` when the foreground window is
/// not a live, visible, non-minimized top-level foreign window or when process
/// identity cannot be pinned.
#[must_use]
pub fn capture_insertion_target(
    excluded_window: Option<isize>,
    generation: u64,
) -> Option<InsertionTarget> {
    #[cfg(windows)]
    {
        let focus = ansa_platform_windows::capture_foreground_target(excluded_window)?;
        Some(ansa_platform_windows::insertion_target_from_focus(
            &focus, generation,
        ))
    }
    #[cfg(not(windows))]
    {
        let _ = (excluded_window, generation);
        None
    }
}

/// Explicitly unsupported host for macOS/Linux (and any other desktop).
#[cfg(not(windows))]
#[derive(Debug)]
struct UnsupportedInsertionHost;

#[cfg(not(windows))]
impl InsertionHost for UnsupportedInsertionHost {
    fn write_clipboard(&mut self, _content: &ClipboardContent) -> Result<u64, HostFailure> {
        Err(HostFailure::Unsupported)
    }

    fn clipboard_sequence(&mut self) -> u64 {
        0
    }

    fn clipboard_owner(&mut self) -> ClipboardOwner {
        ClipboardOwner::Unknown
    }

    fn observe_target(&mut self, _target: &InsertionTarget) -> Result<ObservedTarget, HostFailure> {
        Err(HostFailure::TargetQuery)
    }

    fn request_focus(&mut self, _target: &InsertionTarget) -> FocusOutcome {
        FocusOutcome::Denied
    }

    fn send_paste(&mut self, _target: &InsertionTarget, _expected_sequence: u64) -> PasteAttempt {
        PasteAttempt::Unsupported
    }

    fn observe_insertion(
        &mut self,
        _target: &InsertionTarget,
        _expected: &ClipboardContent,
    ) -> InsertionEvidence {
        InsertionEvidence::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> InsertionTarget {
        InsertionTarget {
            process_id: 1,
            process_created_at: 2,
            window_handle: 3,
            window_thread_id: 4,
            generation: 5,
            permission: TargetPermission::Unknown,
            foreground: false,
        }
    }

    #[test]
    fn the_system_host_never_fabricates_destination_evidence() {
        let mut host = system_insertion_host();
        assert_eq!(
            host.observe_insertion(&target(), &ClipboardContent::text("probe")),
            InsertionEvidence::Unavailable
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_host_refuses_unsupported_content_before_writing() {
        let mut host = system_insertion_host();
        let _ = host.clipboard_sequence();
        assert_eq!(
            host.write_clipboard(&ClipboardContent::file_list(vec![
                "C:\\Users\\person\\notes.txt".to_owned()
            ])),
            Err(HostFailure::Unsupported)
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_host_is_explicitly_unsupported() {
        let mut host = system_insertion_host();
        assert_eq!(
            host.write_clipboard(&ClipboardContent::text("probe")),
            Err(HostFailure::Unsupported)
        );
        assert_eq!(host.clipboard_sequence(), 0);
        assert_eq!(host.clipboard_owner(), ClipboardOwner::Unknown);
        assert_eq!(
            host.observe_target(&target()).expect_err("unsupported"),
            HostFailure::TargetQuery
        );
        assert_eq!(host.request_focus(&target()), FocusOutcome::Denied);
        assert_eq!(host.send_paste(&target(), 1), PasteAttempt::Unsupported);
        assert!(capture_insertion_target(None, 1).is_none());
    }
}
