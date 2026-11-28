//! Searchable clipboard history service.
//!
//! [`ClipboardService`] is the application-facing facade over
//! [`crate::ClipboardStore`]. It keeps the existing storage, filtering, sealing
//! and quota policy unchanged and adds:
//!
//! * one `poll` entry point for a host poller;
//! * a bounded, deterministic search that never runs on a render path;
//! * copy/insertion through the shared [`crate::PasteTarget`] transaction, so a
//!   clipboard row and a snippet cannot diverge.
//!
//! ## Privacy and bounds
//!
//! Search inspects at most [`MAX_SEARCH_INSPECTED`] metadata rows, decrypts at
//! most [`MAX_SEARCH_DECRYPTED`] payloads and returns at most
//! [`MAX_SEARCH_RESULTS`] matches. It touches only metadata already held by the
//! store and the sealed backend; it performs no directory scan, network call or
//! unrelated I/O. A locked or private-mode service returns no matches at all.
//! Paused capture is not a search gate: pause only stops new captures.
//!
//! [`ClipboardMatch::Debug`] and [`ClipboardService::Debug`] never print
//! clipboard bodies. They report shape and metadata only.
//!
//! `ClipboardService` is not `Send`: the sealing backend trait is not
//! `Send`-bounded. Own it on one thread (or a dedicated owner thread) and call
//! search from an event handler, never from a render callback.
//!
//! ## What is not implemented here
//!
//! * There is no background listener. A host must call [`ClipboardService::poll`]
//!   on a timer and forward OS lock events to [`ClipboardService::lock`].
//! * Pause and private mode are session state, exactly as in the store. Persist
//!   the user's choice in settings and re-apply it after opening.
//! * Only text rows can be inserted through the text-only `PasteTarget` path.
//!   File-list rows can be previewed and searched; file-list copy/insertion is
//!   not implemented in this slice.

use std::path::Path;

use ansa_vault::Vault;

use crate::content::ClipboardContent;
use crate::error::ClipboardError;
use crate::filter::ClipboardSnapshot;
use crate::insertion::{InsertionConfig, InsertionOutcome, InsertionPolicy, PasteTarget};
use crate::model::{CapturePolicy, ClipboardItem};
use crate::store::{CaptureReport, ClipboardStore, SealBackend, StoreState};

/// Maximum number of results one search returns.
pub const MAX_SEARCH_RESULTS: usize = 200;

/// Maximum number of metadata rows one search inspects, newest first.
pub const MAX_SEARCH_INSPECTED: usize = 512;

/// Maximum number of sealed payloads one search decrypts.
pub const MAX_SEARCH_DECRYPTED: usize = 256;

/// Maximum Unicode scalar values inspected from a search query.
pub const MAX_SEARCH_QUERY_CHARS: usize = 128;

/// Maximum characters in a search-result preview.
pub const SEARCH_PREVIEW_CHARS: usize = 160;

/// Maximum characters returned by [`ClipboardService::preview`].
pub const SERVICE_PREVIEW_CHARS: usize = 160;

/// Internal per-call search budget.
#[derive(Debug, Clone, Copy)]
struct SearchBudget {
    inspected: usize,
    decrypted: usize,
}

impl Default for SearchBudget {
    fn default() -> Self {
        Self {
            inspected: MAX_SEARCH_INSPECTED,
            decrypted: MAX_SEARCH_DECRYPTED,
        }
    }
}

/// One ranked clipboard search hit.
///
/// The item is metadata only; `preview` is a bounded plaintext copy created for
/// display. It is an ordinary allocation and is not wiped on drop: keep it
/// bounded and drop it when the surface closes. `Debug` prints the preview
/// length, never its content.
#[derive(Clone)]
pub struct ClipboardMatch {
    /// Non-sensitive item metadata.
    pub item: ClipboardItem,
    /// Bounded decrypted preview.
    pub preview: String,
    /// Deterministic relevance score; higher is better.
    pub score: u32,
}

impl std::fmt::Debug for ClipboardMatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardMatch")
            .field("item", &self.item)
            .field("score", &self.score)
            .field("preview_chars", &self.preview.chars().count())
            .finish_non_exhaustive()
    }
}

/// A sealed, searchable clipboard history plus its session controls.
pub struct ClipboardService {
    store: ClipboardStore,
    last_sequence: Option<u64>,
}

impl std::fmt::Debug for ClipboardService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardService")
            .field("store", &self.store)
            .field("last_sequence", &self.last_sequence)
            .finish_non_exhaustive()
    }
}

impl ClipboardService {
    /// Open a service backed by an already-open vault.
    ///
    /// The capture policy is normalized and enforced by the store. Memory-only
    /// vaults keep history and payloads in memory; this crate never creates a
    /// plaintext fallback.
    pub fn open(
        root: impl AsRef<Path>,
        policy: CapturePolicy,
        vault: Vault,
    ) -> Result<Self, ClipboardError> {
        Ok(Self {
            store: ClipboardStore::open(root, policy, vault)?,
            last_sequence: None,
        })
    }

    /// Open a service with an explicit sealing backend.
    ///
    /// This is the deterministic test/embedding constructor, matching
    /// [`ClipboardStore::open_with_backend`]. Production code should use
    /// [`Self::open`].
    #[doc(hidden)]
    pub fn open_with_backend(
        root: impl AsRef<Path>,
        policy: CapturePolicy,
        backend: Box<dyn SealBackend>,
    ) -> Result<Self, ClipboardError> {
        Ok(Self {
            store: ClipboardStore::open_with_backend(root, policy, backend)?,
            last_sequence: None,
        })
    }

    /// Read and capture the current native selection.
    ///
    /// A locked, paused or private-mode store returns a `Skipped` report without
    /// asking the desktop for clipboard contents. A repeated native sequence is
    /// reported as `Duplicate` by the store and is not sealed again.
    pub fn poll(&mut self, now: u64) -> Result<CaptureReport, ClipboardError> {
        let report = self.store.capture_current(now)?;
        if let CaptureReport::Stored(record) = &report {
            self.last_sequence = Some(record.item.sequence);
        }
        Ok(report)
    }

    /// Capture a snapshot supplied by an embedding host or a test.
    ///
    /// This does not read the desktop. The session gate, offer filters, quota
    /// and duplicate-sequence rules are the same as [`ClipboardStore::capture`].
    /// A sequence already seen by this service is reported as `Duplicate`
    /// before any payload work; [`Self::clear`] and deleting that row reset the
    /// local memory of it.
    pub fn capture_snapshot(
        &mut self,
        snapshot: ClipboardSnapshot,
        now: u64,
    ) -> Result<CaptureReport, ClipboardError> {
        let sequence = snapshot.sequence;
        if sequence != 0 && self.last_sequence == Some(sequence) {
            return Ok(CaptureReport::Duplicate);
        }
        let report = self.store.capture(snapshot, now)?;
        match &report {
            CaptureReport::Stored(record) => {
                self.last_sequence = Some(record.item.sequence);
            }
            CaptureReport::Duplicate => {
                if sequence != 0 {
                    self.last_sequence = Some(sequence);
                }
            }
            CaptureReport::Skipped(_) => {}
        }
        Ok(report)
    }

    /// Current non-sensitive store state.
    #[must_use]
    pub fn state(&self) -> StoreState {
        self.store.state()
    }

    /// Stored metadata, newest-first.
    #[must_use]
    pub fn items(&self) -> &[ClipboardItem] {
        self.store.items()
    }

    /// Native sequence remembered from the last stored capture, if any.
    #[must_use]
    pub fn last_sequence(&self) -> Option<u64> {
        self.last_sequence
    }

    /// The underlying store, for policy or lifecycle calls not surfaced here.
    #[must_use]
    pub fn store(&self) -> &ClipboardStore {
        &self.store
    }

    /// The underlying store, mutably.
    pub fn store_mut(&mut self) -> &mut ClipboardStore {
        &mut self.store
    }

    /// Decrypt and return a bounded preview for one item.
    pub fn preview(&mut self, id: u64) -> Result<String, ClipboardError> {
        self.store.preview(id, SERVICE_PREVIEW_CHARS)
    }

    /// Search the newest part of the history.
    ///
    /// An empty query returns the most recent items in recency order. A
    /// non-empty query matches the preview text, source application, format and
    /// shape summary. Ordering is deterministic: score descending, then
    /// `captured_at` descending, then `id` descending.
    ///
    /// The call is bounded by [`MAX_SEARCH_INSPECTED`] inspected rows,
    /// [`MAX_SEARCH_DECRYPTED`] decrypted payloads and [`MAX_SEARCH_RESULTS`]
    /// returned matches. It decrypts only while the store is unlocked and
    /// returns no matches when the store is locked or private mode is on. It is
    /// synchronous and touches no unrelated I/O, but it still decrypts sealed
    /// payloads: call it from a worker, never from a render callback.
    pub fn search(
        &mut self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<ClipboardMatch>, ClipboardError> {
        self.search_with_budget(query, limit, SearchBudget::default())
    }

    fn search_with_budget(
        &mut self,
        query: &str,
        limit: usize,
        budget: SearchBudget,
    ) -> Result<Vec<ClipboardMatch>, ClipboardError> {
        let state = self.store.state();
        if state.locked || state.private_mode {
            return Ok(Vec::new());
        }
        let limit = limit.min(MAX_SEARCH_RESULTS);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let inspected = budget.inspected.min(MAX_SEARCH_INSPECTED);
        let decrypt_budget = budget.decrypted.min(MAX_SEARCH_DECRYPTED);
        let bounded_query: String = query.chars().take(MAX_SEARCH_QUERY_CHARS).collect();
        let query = normalize(&bounded_query);
        let query_tokens = tokens(&query);

        // Collect ids first so the immutable items borrow ends before each
        // decrypt call needs the store mutably.
        let ids: Vec<u64> = self
            .store
            .items()
            .iter()
            .take(inspected)
            .map(|item| item.id)
            .collect();
        let mut decrypted = 0usize;
        let mut matches = Vec::new();
        for (index, id) in ids.into_iter().enumerate() {
            if decrypted >= decrypt_budget {
                break;
            }
            let decrypted_item = match self.store.decrypt_item(id) {
                Ok(item) => item,
                Err(ClipboardError::Locked) => return Ok(Vec::new()),
                // A corrupt or concurrently removed row is skipped; one bad
                // payload must not make the rest of the history unsearchable.
                Err(_) => continue,
            };
            decrypted += 1;
            let preview = decrypted_item.content.preview(SEARCH_PREVIEW_CHARS);
            let score = if query.is_empty() {
                MAX_SEARCH_INSPECTED.saturating_sub(index) as u32
            } else {
                score_match(&query, &query_tokens, &preview, &decrypted_item.item)
            };
            if score > 0 {
                matches.push(ClipboardMatch {
                    item: decrypted_item.item,
                    preview,
                    score,
                });
                if query.is_empty() && matches.len() >= limit {
                    // Recency order is already final for an empty query.
                    break;
                }
            }
        }
        matches.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| right.item.captured_at.cmp(&left.item.captured_at))
                .then_with(|| right.item.id.cmp(&left.item.id))
        });
        matches.truncate(limit);
        Ok(matches)
    }

    /// Copy an item and, when policy and evidence allow, paste it into the
    /// target captured by `target`.
    ///
    /// The item is decrypted here and written through the shared
    /// [`PasteTarget`] path, so the checked copy-first transaction and its
    /// truthful [`InsertionOutcome`] are unchanged. Only text rows are
    /// supported; a file-list row returns
    /// [`ClipboardError::InvalidArgument`] rather than reformatting paths into
    /// text. File-list copy/insertion is not implemented in this slice.
    ///
    /// [`InsertionPolicy::CopyOnly`] works even when the host only supports
    /// clipboard writes. Automatic insertion still reports `Unverified` when
    /// the host has no destination evidence, never `Inserted`.
    pub fn copy_or_insert(
        &mut self,
        id: u64,
        target: &mut dyn PasteTarget,
        policy: InsertionPolicy,
        config: InsertionConfig,
    ) -> Result<InsertionOutcome, ClipboardError> {
        let decrypted = self.store.decrypt_item(id)?;
        let ClipboardContent::Text(text) = &decrypted.content else {
            return Err(ClipboardError::InvalidArgument {
                reason: "only text clipboard items can be pasted; file-list insertion is not implemented",
            });
        };
        Ok(target.paste_text(text, policy, config))
    }

    /// Pin or unpin an item. Returns `false` when the id is unknown.
    pub fn pin(&mut self, id: u64, pinned: bool) -> Result<bool, ClipboardError> {
        self.store.set_pinned(id, pinned)
    }

    /// Delete one item and its sealed payload.
    pub fn delete(&mut self, id: u64) -> Result<bool, ClipboardError> {
        let sequence = self.store.item(id).map(|item| item.sequence);
        let deleted = self.store.delete_item(id)?;
        if deleted && sequence.is_some() && sequence == self.last_sequence {
            self.last_sequence = None;
        }
        Ok(deleted)
    }

    /// Delete every item and sealed payload, including pinned rows.
    pub fn clear(&mut self) -> Result<usize, ClipboardError> {
        let removed = self.store.clear_all()?;
        self.last_sequence = None;
        Ok(removed)
    }

    /// Pause or resume capture. Stored items are unaffected.
    ///
    /// Session-only; persist the choice in settings and re-apply it after
    /// reopening the service.
    pub fn set_paused(&mut self, paused: bool) {
        if paused {
            self.store.pause();
        } else {
            self.store.resume();
        }
    }

    /// Enable or disable private mode. Stored items are untouched; search is
    /// gated while the flag is on.
    pub fn set_private_mode(&mut self, enabled: bool) {
        self.store.set_private_mode(enabled);
    }

    /// Lock capture, decryption and search, and wipe the preview cache.
    pub fn lock(&mut self) {
        self.store.lock();
    }

    /// Unlock and rebuild the metadata index from disk.
    ///
    /// Paused and private-mode flags are preserved. A native vault may prompt;
    /// call only in response to an explicit unlock action.
    pub fn unlock(&mut self) -> Result<(), ClipboardError> {
        self.store.unlock()
    }
}

/// Characters that separate words for local matching.
fn is_separator(character: char) -> bool {
    matches!(character, '-' | '_' | '.' | '/' | '\\' | ':' | ',' | ';')
}

/// Lowercase and collapse whitespace/separators, matching the launcher search
/// normalization closely enough for clipboard previews.
fn normalize(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut pending_space = false;
    for character in input.chars().flat_map(char::to_lowercase) {
        if character.is_whitespace() || is_separator(character) {
            if !output.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                output.push(' ');
                pending_space = false;
            }
            output.push(character);
        }
    }
    output
}

fn tokens(normalized: &str) -> Vec<String> {
    normalized.split_whitespace().map(str::to_owned).collect()
}

/// Deterministic relevance score for one decrypted row.
fn score_match(query: &str, query_tokens: &[String], preview: &str, item: &ClipboardItem) -> u32 {
    let preview = normalize(preview);
    let source = item
        .source
        .as_ref()
        .map_or_else(String::new, |source| normalize(source.name()));
    let format = normalize(item.format.label());
    let summary = normalize(&item.summary.label());

    if preview == query {
        return 1000;
    }
    if preview.starts_with(query) {
        return 950;
    }
    if preview.contains(query) {
        return 900;
    }
    if source.contains(query) {
        return 800;
    }
    if format.contains(query) {
        return 700;
    }
    if summary.contains(query) {
        return 650;
    }
    if !query_tokens.is_empty() {
        if query_tokens.iter().all(|token| preview.contains(token)) {
            return 600;
        }
        if query_tokens.iter().all(|token| source.contains(token)) {
            return 550;
        }
        if query_tokens.iter().all(|token| summary.contains(token)) {
            return 500;
        }
    }
    if is_subsequence(query, &preview) {
        return 400;
    }
    if is_subsequence(query, &source) {
        return 300;
    }
    0
}

/// Case/space-insensitive subsequence check used as a bounded fuzzy fallback.
fn is_subsequence(query: &str, haystack: &str) -> bool {
    let mut remaining = query.chars().filter(|character| !character.is_whitespace());
    let mut next = remaining.next();
    if next.is_none() {
        return false;
    }
    for character in haystack.chars() {
        match next {
            Some(needle) if character == needle => {
                next = remaining.next();
                if next.is_none() {
                    return true;
                }
            }
            _ => {}
        }
    }
    next.is_none()
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ansa_vault::Vault;

    use super::*;
    use crate::filter::{CaptureRejection, ClipboardSnapshot};
    use crate::insertion::{
        ClipboardOwner, FocusOutcome, HostFailure, InsertionEvidence, InsertionHost,
        InsertionTarget, ObservedTarget, PasteAttempt, TargetPermission, TransactionPaste,
    };
    use crate::model::{SourceApp, SourceConfidence};
    use crate::store::MemorySealBackend;

    fn service(dir: &Path) -> ClipboardService {
        ClipboardService::open_with_backend(
            dir,
            CapturePolicy::default(),
            Box::new(MemorySealBackend::new()),
        )
        .expect("service opens")
    }

    fn capture(service: &mut ClipboardService, sequence: u64, text: &str, at: u64) -> u64 {
        let report = service
            .capture_snapshot(ClipboardSnapshot::text(sequence, text), at)
            .expect("capture");
        match report {
            CaptureReport::Stored(record) => record.item.id,
            other => panic!("expected stored, got {other}"),
        }
    }

    #[derive(Default)]
    struct RecordingPaste {
        text: Option<String>,
        outcome: Option<InsertionOutcome>,
    }

    impl PasteTarget for RecordingPaste {
        fn paste_text(
            &mut self,
            text: &str,
            _policy: InsertionPolicy,
            _config: InsertionConfig,
        ) -> InsertionOutcome {
            self.text = Some(text.to_owned());
            self.outcome
                .clone()
                .unwrap_or(InsertionOutcome::Copied { sequence: 1 })
        }
    }

    fn target() -> InsertionTarget {
        InsertionTarget {
            process_id: 41,
            process_created_at: 42,
            window_handle: 43,
            window_thread_id: 44,
            generation: 7,
            permission: TargetPermission::Allowed,
            foreground: true,
        }
    }

    fn observed() -> ObservedTarget {
        ObservedTarget {
            exists: true,
            process_id: 41,
            process_created_at: 42,
            window_handle: 43,
            window_thread_id: 44,
            generation: 7,
            permission: TargetPermission::Allowed,
            secure_input: false,
            ime_composing: false,
            foreground: true,
        }
    }

    /// A host that only implements clipboard writes; paste input is explicitly
    /// unsupported, modelling a copy-only native path.
    struct WriteOnlyHost {
        sequence: u64,
        owner: ClipboardOwner,
        pasted: bool,
    }

    impl WriteOnlyHost {
        fn new() -> Self {
            Self {
                sequence: 10,
                owner: ClipboardOwner::Ours,
                pasted: false,
            }
        }
    }

    impl InsertionHost for WriteOnlyHost {
        fn write_clipboard(&mut self, _content: &ClipboardContent) -> Result<u64, HostFailure> {
            self.sequence += 1;
            self.owner = ClipboardOwner::Ours;
            Ok(self.sequence)
        }

        fn clipboard_sequence(&mut self) -> u64 {
            self.sequence
        }

        fn clipboard_owner(&mut self) -> ClipboardOwner {
            self.owner
        }

        fn observe_target(
            &mut self,
            _target: &InsertionTarget,
        ) -> Result<ObservedTarget, HostFailure> {
            Ok(observed())
        }

        fn request_focus(&mut self, _target: &InsertionTarget) -> FocusOutcome {
            FocusOutcome::Granted
        }

        fn send_paste(
            &mut self,
            _target: &InsertionTarget,
            _expected_sequence: u64,
        ) -> PasteAttempt {
            self.pasted = true;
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

    fn enabled() -> InsertionConfig {
        InsertionConfig {
            automatic_enabled: true,
            allow_focus_request: true,
            allow_input_injection: true,
        }
    }

    #[derive(Clone)]
    struct CountingBackend {
        inner: MemorySealBackend,
        opens: Arc<AtomicUsize>,
    }

    impl CountingBackend {
        fn new() -> Self {
            Self {
                inner: MemorySealBackend::new(),
                opens: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn opens(&self) -> usize {
            self.opens.load(Ordering::SeqCst)
        }
    }

    impl SealBackend for CountingBackend {
        fn seal(&self, alias: &str, plaintext: &[u8]) -> Result<(), ClipboardError> {
            self.inner.seal(alias, plaintext)
        }

        fn open(&self, alias: &str) -> Result<Vec<u8>, ClipboardError> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.inner.open(alias)
        }

        fn delete(&self, alias: &str) -> Result<bool, ClipboardError> {
            self.inner.delete(alias)
        }

        fn lock(&self) {
            self.inner.lock();
        }

        fn unlock(&self) {
            self.inner.unlock();
        }

        fn is_locked(&self) -> bool {
            self.inner.is_locked()
        }
    }

    #[test]
    fn capture_search_and_copy_only_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let id = capture(&mut service, 1, "needle in a haystack", 10);

        let matches = service.search("needle", 10).expect("search");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].item.id, id);
        assert!(matches[0].preview.contains("needle"));

        let mut recording = RecordingPaste::default();
        let outcome = service
            .copy_or_insert(
                id,
                &mut recording,
                InsertionPolicy::CopyOnly,
                InsertionConfig::default(),
            )
            .expect("copy");
        assert_eq!(outcome, InsertionOutcome::Copied { sequence: 1 });
        assert_eq!(recording.text.as_deref(), Some("needle in a haystack"));

        // A write-only host still copies truthfully and never claims insertion.
        let mut host = WriteOnlyHost::new();
        let insertion_target = target();
        let outcome = {
            let mut paste = TransactionPaste::new(&mut host, &insertion_target);
            service
                .copy_or_insert(
                    id,
                    &mut paste,
                    InsertionPolicy::CopyOnly,
                    InsertionConfig::default(),
                )
                .expect("copy through transaction")
        };
        assert_eq!(outcome, InsertionOutcome::Copied { sequence: 11 });
        assert!(!outcome.claims_inserted());
        assert!(!host.pasted);

        // Automatic is a truthful fallback when input is unsupported.
        let outcome = {
            let mut paste = TransactionPaste::new(&mut host, &insertion_target);
            service
                .copy_or_insert(id, &mut paste, InsertionPolicy::Automatic, enabled())
                .expect("automatic fallback")
        };
        assert!(matches!(outcome, InsertionOutcome::CopyFallback { .. }));
        assert!(!outcome.claims_inserted());
    }

    #[test]
    fn search_is_bounded_and_deterministically_ordered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = CountingBackend::new();
        let handle = backend.clone();
        let mut service = ClipboardService::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect("service");
        for index in 0..6 {
            capture(
                &mut service,
                index + 1,
                &format!("alpha item {index}"),
                index + 1,
            );
        }

        let matches = service
            .search_with_budget(
                "alpha",
                10,
                SearchBudget {
                    inspected: 3,
                    decrypted: 2,
                },
            )
            .expect("bounded search");
        assert_eq!(matches.len(), 2, "the decrypt budget must cap results");
        assert_eq!(handle.opens(), 2, "only the budgeted rows are decrypted");
        assert!(
            matches
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
        assert!(matches[0].item.captured_at >= matches[1].item.captured_at);

        let limited = service.search("alpha", 3).expect("limited search");
        assert_eq!(limited.len(), 3);
        assert_eq!(limited[0].item.captured_at, 6);
    }

    #[test]
    fn empty_query_returns_recent_items_and_searches_source_and_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let first = capture(&mut service, 1, "one", 1);
        let second = capture(&mut service, 2, "two", 2);
        let third = capture(&mut service, 3, "three", 3);

        let recent = service.search("", 2).expect("recent");
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].item.id, third);
        assert_eq!(recent[1].item.id, second);

        let report = service
            .capture_snapshot(
                ClipboardSnapshot::text(4, "editor source row").with_source(
                    SourceApp::new("Code").expect("source"),
                    SourceConfidence::Probable,
                ),
                4,
            )
            .expect("capture source");
        let CaptureReport::Stored(source_record) = report else {
            panic!("expected stored");
        };
        let by_source = service.search("code", 10).expect("source search");
        assert!(
            by_source
                .iter()
                .any(|item| item.item.id == source_record.item.id)
        );
        assert!(!by_source.iter().any(|item| item.item.id == first));

        let report = service
            .capture_snapshot(
                ClipboardSnapshot::file_list(5, vec!["C:\\Users\\person\\notes.txt".to_owned()]),
                5,
            )
            .expect("capture files");
        let CaptureReport::Stored(files) = report else {
            panic!("expected stored");
        };
        let by_format = service.search("file list", 10).expect("format search");
        assert!(by_format.iter().any(|item| item.item.id == files.item.id));
    }

    #[test]
    fn locked_and_private_services_return_no_matches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let id = capture(&mut service, 1, "locked sentinel", 1);

        service.lock();
        assert!(service.state().locked);
        assert!(
            service
                .search("sentinel", 10)
                .expect("locked search")
                .is_empty()
        );
        assert!(matches!(
            service.preview(id).expect_err("locked preview"),
            ClipboardError::Locked
        ));

        service.unlock().expect("unlock");
        assert_eq!(service.search("sentinel", 10).expect("search").len(), 1);

        service.set_private_mode(true);
        assert!(
            service
                .search("sentinel", 10)
                .expect("private search")
                .is_empty()
        );
        assert_eq!(
            service
                .capture_snapshot(ClipboardSnapshot::text(2, "private capture"), 2)
                .expect("capture"),
            CaptureReport::Skipped(CaptureRejection::PrivateMode)
        );
        service.set_private_mode(false);
        assert!(service.search("private", 10).expect("search").is_empty());

        service.set_paused(true);
        assert_eq!(
            service
                .capture_snapshot(ClipboardSnapshot::text(3, "paused capture"), 3)
                .expect("capture"),
            CaptureReport::Skipped(CaptureRejection::Paused)
        );
    }

    #[test]
    fn pin_delete_and_clear_are_reflected_in_history() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let first = capture(&mut service, 1, "first", 1);
        let second = capture(&mut service, 2, "second", 2);

        assert!(service.pin(first, true).expect("pin"));
        assert!(
            service
                .items()
                .iter()
                .find(|item| item.id == first)
                .expect("pinned item")
                .pinned
        );

        assert!(service.delete(first).expect("delete"));
        assert!(service.items().iter().all(|item| item.id != first));
        assert_eq!(service.clear().expect("clear"), 1);
        assert!(service.items().is_empty());
        assert!(service.items().iter().all(|item| item.id != second));
    }

    #[test]
    fn file_list_rows_are_not_reformatted_into_text_insertion() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let report = service
            .capture_snapshot(
                ClipboardSnapshot::file_list(1, vec!["C:\\Users\\person\\notes.txt".to_owned()]),
                1,
            )
            .expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("expected stored");
        };
        let error = service
            .copy_or_insert(
                record.item.id,
                &mut RecordingPaste::default(),
                InsertionPolicy::CopyOnly,
                InsertionConfig::default(),
            )
            .expect_err("file lists are not pasted as text");
        assert!(matches!(error, ClipboardError::InvalidArgument { .. }));
    }

    #[test]
    fn debug_output_never_contains_clipboard_bodies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        let sentinel = "debug sentinel 7e1f4c";
        capture(&mut service, 1, sentinel, 1);
        let matches = service.search("debug", 5).expect("search");
        assert_eq!(matches.len(), 1);

        for rendered in [
            format!("{service:?}"),
            format!("{:?}", service.items()),
            format!("{matches:?}"),
        ] {
            assert!(
                !rendered.contains(sentinel),
                "clipboard body reached Debug output: {rendered}"
            );
        }
    }

    #[test]
    fn duplicate_native_sequence_is_reported_without_a_second_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut service = service(dir.path());
        capture(&mut service, 9, "one", 1);
        assert_eq!(
            service
                .capture_snapshot(ClipboardSnapshot::text(9, "one"), 2)
                .expect("duplicate"),
            CaptureReport::Duplicate
        );
        assert_eq!(service.items().len(), 1);
        service.clear().expect("clear");
        // After an explicit clear the same sequence is capturable again.
        assert!(matches!(
            service
                .capture_snapshot(ClipboardSnapshot::text(9, "one"), 3)
                .expect("recapture"),
            CaptureReport::Stored(_)
        ));
    }

    #[test]
    #[ignore = "reads the real clipboard; run manually on a test workstation"]
    fn real_clipboard_poll_and_search_probe() {
        // This is intentionally ignored: an automated test must not inspect a
        // developer's clipboard. Debug/Display output here reports shape and
        // counts only, never clipboard text.
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = Vault::memory_only().expect("memory-only vault");
        let mut service = ClipboardService::open(dir.path(), CapturePolicy::default(), vault)
            .expect("service opens");
        match service.poll(0) {
            Ok(report) => {
                println!("poll: {report}; state: {:?}", service.state());
                let matches = service.search("", 5).expect("search");
                println!("recent search results: {}", matches.len());
            }
            Err(error) => println!("poll returned: {error}"),
        }
    }
}
