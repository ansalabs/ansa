//! Sealed clipboard history storage.
//!
//! Layout under the store root:
//!
//! ```text
//! <store>/.lock                   cross-process single-instance lock
//! <store>/manifest.json           clipboard-owned alias manifest
//! <store>/history.json            bounded, non-sensitive metadata
//! <vault>/secrets/ansa-clip-<store>-<id>.sealed   vault envelope
//! ```
//!
//! The metadata file never contains clipboard text or paths. Payloads are
//! encoded into a small binary envelope, sealed through [`SealBackend`] and
//! written only as ciphertext. [`ClipboardStore::capture`] filters before it
//! seals anything, so rejected content leaves no file, metadata row or preview
//! cache entry.
//!
//! ## Namespace and cleanup
//!
//! Aliases carry a random per-store identifier. `manifest.json` records the
//! aliases this store wrote, before the sealed payload exists. Automatic
//! cleanup only deletes aliases listed in that manifest, unreferenced by
//! non-empty metadata, and carrying the current store identifier. A missing or
//! empty history never triggers destructive cleanup; only an explicit
//! [`ClipboardStore::clear_all`] sweeps every manifest entry.
//!
//! ## Legacy migration
//!
//! A store written before alias namespacing has `history.json` without
//! `store_id` and sealed payloads under `ansa-clip-<id>`, with no manifest.
//! Opening it performs an explicit migration: every legacy payload is decrypted
//! in a preflight pass, new namespaced aliases are written, upgraded metadata is
//! committed, and only then are the old aliases deleted. Any decryption failure
//! aborts before writes with [`ClipboardError::LegacyLayout`] and leaves the old
//! store intact. A metadata/manifest state that cannot be identified safely is
//! also refused rather than presented as usable.
//!
//! ## Single instance
//!
//! Opening a store takes a non-blocking cross-process lock on `<store>/.lock`.
//! A second open returns [`ClipboardError::AlreadyLocked`]. Windows holds the
//! lock through a no-share file handle, so a crash releases it; the lock file
//! remains on disk by design. Two concurrent stores cannot interleave captures
//! or cleanup.
//!
//! ## Locking
//!
//! [`ClipboardStore::lock`] stops capture and decryption and wipes the bounded
//! preview cache. It also locks the underlying vault. An external vault lock is
//! observed on the next operation and treated the same way. Unlocking rebuilds
//! the metadata index from disk; it never replays captures, so entries are not
//! duplicated.
//!
//! Pause and private mode are **session state**: they are not written to disk
//! and reset when the store is reopened. The host must persist the user's
//! choices in settings and re-apply them. The capture policy is likewise
//! supplied by the caller on each open.
//!
//! ## Honest limits
//!
//! DPAPI is user-bound, not passphrase-bound; on macOS/Linux the OS keyring
//! provider policy decides which same-user processes can read the vault key.
//! The lock is a session gate and cannot stop another process the OS/provider
//! allows to open the sealed files. Wiping in-memory previews is best-effort:
//! the allocator and the operating system may retain old pages. Payload
//! deletion is authoritative in metadata first; a failed ciphertext delete
//! leaves a manifest tombstone for a later non-empty cleanup or explicit clear.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use ansa_vault::{Vault, VaultError};
use serde::{Deserialize, Serialize};

use crate::content::{ClipboardContent, wipe_bytes, wipe_string};
use crate::error::ClipboardError;
use crate::filter::{
    CaptureGate, CaptureRejection, ClipboardSnapshot, FilterOutcome, evaluate, gate_rejection,
};
use crate::lock::StoreLock;
use crate::model::{
    ABSOLUTE_MAX_ITEMS, CapturePolicy, ClipboardHistory, ClipboardItem, HistoryError, ItemDraft,
    ItemSummary, SourceApp, SourceConfidence,
};

const METADATA_FILE: &str = "history.json";
const MANIFEST_FILE: &str = "manifest.json";
const METADATA_VERSION: u32 = 1;
const MANIFEST_VERSION: u32 = 1;
const MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_MANIFEST_ALIASES: usize = ABSOLUTE_MAX_ITEMS + 512;
const STORE_ID_CHARS: usize = 32;
const TEMP_PREFIX: &str = ".tmp-history-";
const ALIAS_PREFIX: &str = ansa_vault::CLIPBOARD_SECRET_PREFIX;
const ENVELOPE_MAGIC: &[u8; 4] = b"ACB1";
const ENVELOPE_VERSION: u8 = 1;
const FORMAT_TEXT: u8 = 1;
const FORMAT_FILE_LIST: u8 = 2;
const FORMAT_IMAGE: u8 = 3;
const FORMAT_DIB: u8 = 4;
const FORMAT_DIB_V5: u8 = 5;
const MAX_ENVELOPE_BYTES: usize = 1000 * 1024;
const MAX_FILE_ENTRIES: usize = 65_536;
const MAX_PREVIEW_ENTRIES: usize = 32;
const MAX_PREVIEW_BYTES: usize = 16 * 1024;
const MAX_PREVIEW_CHARS: usize = 512;

/// Vault context prefix for a named secret; the context tag is stored with the
/// in-memory payload and counts toward the encoded budget.
const VAULT_CONTEXT_PREFIX: &str = "secret:";
/// Conservative framing allowance for one in-memory vault secret: the XChaCha
/// nonce and tag are 40 bytes, plus slack for future envelope changes.
const VAULT_ENCODED_OVERHEAD: usize = 64;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Storage for sealed payloads.
///
/// [`VaultBackend`] is the production implementation. [`MemorySealBackend`] is
/// an explicit test double and must not be used for real data.
pub trait SealBackend: Send + Sync {
    /// Seal `plaintext` under `alias`.
    fn seal(&self, alias: &str, plaintext: &[u8]) -> Result<(), ClipboardError>;
    /// Seal `plaintext` under `alias` while removing `remove_aliases`.
    ///
    /// A backend that budgets its encoded representation must implement this
    /// transactionally: a quota, count or cryptographic failure must leave
    /// every existing payload, including the removals, untouched. The default
    /// delegates to [`Self::seal`] for backends without such a budget; the
    /// caller deletes the removals after the metadata commit.
    fn seal_replacing(
        &self,
        alias: &str,
        plaintext: &[u8],
        remove_aliases: &[&str],
    ) -> Result<(), ClipboardError> {
        let _ = remove_aliases;
        self.seal(alias, plaintext)
    }
    /// Open the sealed payload stored under `alias`.
    fn open(&self, alias: &str) -> Result<Vec<u8>, ClipboardError>;
    /// Delete the payload under `alias`; returns whether one existed.
    fn delete(&self, alias: &str) -> Result<bool, ClipboardError>;
    /// Lock the backend for this session.
    fn lock(&self);
    /// Unlock the backend for this session.
    fn unlock(&self);
    /// Explicitly unlock, allowing the backend to report recovery errors.
    fn try_unlock(&self) -> Result<(), ClipboardError> {
        self.unlock();
        if self.is_locked() {
            return Err(ClipboardError::Locked);
        }
        Ok(())
    }
    /// Authenticate an explicitly passphrase-backed backend.
    fn unlock_with_passphrase(&self, _: &[u8]) -> Result<(), ClipboardError> {
        Err(ClipboardError::InvalidArgument {
            reason: "this clipboard backend does not accept a passphrase",
        })
    }
    /// Whether sealed operations currently fail.
    fn is_locked(&self) -> bool;

    /// Encoded in-memory limit for a volatile backend, if it enforces one.
    ///
    /// The limit covers the backend's own encoded representation (for example
    /// hexadecimal ciphertext), not the plaintext. `None` means the backend has
    /// no encoded in-memory budget, so history quotas are the only bound.
    fn encoded_memory_limit(&self) -> Option<usize> {
        None
    }

    /// Estimated encoded bytes this backend stores for `plaintext_len` under
    /// `alias`, or `None` when [`Self::encoded_memory_limit`] is `None`.
    ///
    /// The estimate must not undercount the backend's actual encoded size; a
    /// slight overestimate only evicts history earlier.
    fn encoded_memory_cost(&self, alias: &str, plaintext_len: usize) -> Option<usize> {
        let _ = (alias, plaintext_len);
        None
    }
}

/// Production backend that delegates to [`ansa_vault::Vault`].
#[derive(Debug)]
pub struct VaultBackend {
    vault: Vault,
}

impl VaultBackend {
    /// Wrap an opened vault.
    #[must_use]
    pub fn new(vault: Vault) -> Self {
        Self { vault }
    }
}

impl SealBackend for VaultBackend {
    fn seal(&self, alias: &str, plaintext: &[u8]) -> Result<(), ClipboardError> {
        self.vault.put_secret(alias, plaintext)?;
        Ok(())
    }

    fn seal_replacing(
        &self,
        alias: &str,
        plaintext: &[u8],
        remove_aliases: &[&str],
    ) -> Result<(), ClipboardError> {
        self.vault
            .put_secret_replacing(alias, plaintext, remove_aliases)?;
        Ok(())
    }

    fn open(&self, alias: &str) -> Result<Vec<u8>, ClipboardError> {
        Ok(self.vault.get_secret(alias)?)
    }

    fn delete(&self, alias: &str) -> Result<bool, ClipboardError> {
        Ok(self.vault.delete_secret(alias)?)
    }

    fn lock(&self) {
        self.vault.lock();
    }

    fn unlock(&self) {
        self.vault.unlock();
    }

    fn try_unlock(&self) -> Result<(), ClipboardError> {
        Ok(self.vault.try_unlock()?)
    }

    fn unlock_with_passphrase(&self, passphrase: &[u8]) -> Result<(), ClipboardError> {
        Ok(self.vault.unlock_with_passphrase(passphrase)?)
    }

    fn is_locked(&self) -> bool {
        self.vault.is_locked()
    }

    fn encoded_memory_limit(&self) -> Option<usize> {
        (!self.vault.status().mode.is_persistent()).then_some(ansa_vault::MAX_MEMORY_SECRET_BYTES)
    }

    fn encoded_memory_cost(&self, alias: &str, plaintext_len: usize) -> Option<usize> {
        if self.vault.status().mode.is_persistent() {
            return None;
        }
        let alias_len = alias.len();
        let context_len = VAULT_CONTEXT_PREFIX.len().saturating_add(alias_len);
        Some(
            alias_len
                .saturating_mul(2)
                .saturating_add(context_len)
                .saturating_add(
                    plaintext_len
                        .saturating_add(VAULT_ENCODED_OVERHEAD)
                        .saturating_mul(2),
                ),
        )
    }
}

#[derive(Default)]
struct MemoryState {
    secrets: std::collections::BTreeMap<String, Vec<u8>>,
    locked: bool,
}

/// In-memory test double.
///
/// This type stores plaintext in memory and performs **no encryption**. It is
/// hidden from the public documentation and intended only for tests. It is
/// never selected by [`ClipboardStore::open`]. Do not use it for real data.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct MemorySealBackend {
    state: Arc<Mutex<MemoryState>>,
}

impl fmt::Debug for MemorySealBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemorySealBackend")
            .field("entries", &self.len())
            .field("locked", &self.is_locked())
            .finish()
    }
}

impl MemorySealBackend {
    /// Create an empty, unlocked test backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored aliases.
    #[must_use]
    pub fn len(&self) -> usize {
        self.state.lock().map_or(0, |state| state.secrets.len())
    }

    /// Whether no payload is stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether `alias` has a stored payload.
    #[must_use]
    pub fn contains(&self, alias: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.secrets.contains_key(alias))
    }

    /// Sorted aliases currently stored.
    #[must_use]
    pub fn aliases(&self) -> Vec<String> {
        self.state.lock().map_or_else(
            |_| Vec::new(),
            |state| state.secrets.keys().cloned().collect(),
        )
    }

    fn with_state<T>(
        &self,
        operation: &'static str,
        action: impl FnOnce(&mut MemoryState) -> T,
    ) -> Result<T, ClipboardError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ClipboardError::Backend { operation })?;
        Ok(action(&mut state))
    }
}

impl SealBackend for MemorySealBackend {
    fn seal(&self, alias: &str, plaintext: &[u8]) -> Result<(), ClipboardError> {
        self.with_state("seal", |state| {
            if state.locked {
                return Err(ClipboardError::Locked);
            }
            state.secrets.insert(alias.to_owned(), plaintext.to_vec());
            Ok(())
        })?
    }

    fn open(&self, alias: &str) -> Result<Vec<u8>, ClipboardError> {
        self.with_state("open", |state| {
            if state.locked {
                return Err(ClipboardError::Locked);
            }
            state
                .secrets
                .get(alias)
                .cloned()
                .ok_or(ClipboardError::ItemNotFound)
        })?
    }

    fn delete(&self, alias: &str) -> Result<bool, ClipboardError> {
        self.with_state("delete", |state| {
            if state.locked {
                return Err(ClipboardError::Locked);
            }
            Ok(state.secrets.remove(alias).is_some())
        })?
    }

    fn lock(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.locked = true;
        }
    }

    fn unlock(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.locked = false;
        }
    }

    fn is_locked(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.locked)
    }
}

/// Non-sensitive store state for status UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreState {
    /// Whether capture and decryption are locked.
    pub locked: bool,
    /// Whether capture is paused.
    pub paused: bool,
    /// Whether private mode is enabled.
    pub private_mode: bool,
    /// Number of stored items.
    pub items: usize,
    /// Total represented payload bytes.
    pub bytes: usize,
}

/// Result of a successful capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRecord {
    /// Stored metadata.
    pub item: ClipboardItem,
    /// Identifiers evicted from metadata and storage.
    pub evicted: Vec<u64>,
}

/// Outcome of one capture attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureReport {
    /// The item was sealed and stored.
    Stored(CaptureRecord),
    /// Capture was deliberately skipped; the rejection contains no content.
    Skipped(CaptureRejection),
    /// The same clipboard sequence was already stored.
    Duplicate,
}

impl CaptureReport {
    /// Whether an item was stored.
    #[must_use]
    pub fn is_stored(&self) -> bool {
        matches!(self, Self::Stored(_))
    }
}

impl fmt::Display for CaptureReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stored(record) => write!(formatter, "stored clipboard item {}", record.item.id),
            Self::Skipped(reason) => write!(formatter, "skipped clipboard capture: {reason}"),
            Self::Duplicate => formatter.write_str("clipboard sequence was already captured"),
        }
    }
}

/// Explicitly decrypted content returned by [`ClipboardStore::decrypt_item`].
///
/// `Debug` prints metadata only. Dropping the value overwrites the content
/// buffers on a best-effort basis.
pub struct DecryptedItem {
    /// Non-sensitive metadata.
    pub item: ClipboardItem,
    /// Decrypted content.
    pub content: ClipboardContent,
}

impl fmt::Debug for DecryptedItem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DecryptedItem")
            .field("item", &self.item)
            .field("content", &self.content)
            .finish()
    }
}

/// Bounded preview cache cleared on lock.
#[derive(Default)]
struct PreviewCache {
    entries: Vec<PreviewEntry>,
    bytes: usize,
}

struct PreviewEntry {
    id: u64,
    text: String,
}

impl PreviewCache {
    fn insert(&mut self, id: u64, text: String) {
        self.remove(id);
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_PREVIEW_ENTRIES
                || self.bytes.saturating_add(text.len()) > MAX_PREVIEW_BYTES)
        {
            self.pop_oldest();
        }
        self.bytes = self.bytes.saturating_add(text.len());
        self.entries.push(PreviewEntry { id, text });
    }

    fn remove(&mut self, id: u64) {
        if let Some(index) = self.entries.iter().position(|entry| entry.id == id) {
            let mut entry = self.entries.remove(index);
            self.bytes = self.bytes.saturating_sub(entry.text.len());
            wipe_string(&mut entry.text);
        }
    }

    fn pop_oldest(&mut self) {
        if !self.entries.is_empty() {
            let mut entry = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(entry.text.len());
            wipe_string(&mut entry.text);
        }
    }

    fn clear(&mut self) {
        for entry in &mut self.entries {
            wipe_string(&mut entry.text);
        }
        self.entries.clear();
        self.bytes = 0;
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

impl Drop for PreviewCache {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Bounded ownership manifest for clipboard-sealed aliases.
///
/// The manifest is the only source of truth for automatic orphan deletion.
/// An alias is deleted automatically only when it is listed here, carries this
/// store's identifier and is unreferenced by non-empty metadata. A missing or
/// empty history suppresses automatic deletion entirely.
#[derive(Debug, Clone)]
struct Manifest {
    store_id: String,
    aliases: BTreeSet<String>,
    present: bool,
}

impl Manifest {
    fn empty_with_new_id() -> Self {
        Self {
            store_id: generate_store_id(),
            aliases: BTreeSet::new(),
            present: false,
        }
    }

    fn max_item_id(&self) -> Option<u64> {
        self.aliases
            .iter()
            .filter_map(|alias| alias_item_id(&self.store_id, alias))
            .max()
    }

    fn insert(&mut self, alias: String, referenced: &BTreeSet<String>) {
        if self.aliases.len() >= MAX_MANIFEST_ALIASES {
            // Preserve live references and drop old tombstones rather than
            // grow without bound. Dropped tombstones stop being candidates for
            // automatic cleanup; they are never deleted unsafely.
            self.aliases.retain(|candidate| {
                referenced.contains(candidate) || !alias_belongs_to(&self.store_id, candidate)
            });
        }
        self.aliases.insert(alias);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    version: u32,
    store_id: String,
    aliases: Vec<String>,
}

fn generate_store_id() -> String {
    // Two independently seeded `RandomState` hashers provide 128 bits of
    // OS-seeded process randomness. This identifier namespaces clipboard
    // aliases; it is not a secret or an authentication token.
    let mut identifier = String::with_capacity(STORE_ID_CHARS);
    for _ in 0..2 {
        let state = std::collections::hash_map::RandomState::new();
        let mut hasher = state.build_hasher();
        hasher.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos()),
        );
        hasher.write_u32(std::process::id());
        identifier.push_str(&format!("{:016x}", hasher.finish()));
    }
    identifier
}

fn is_valid_store_id(store_id: &str) -> bool {
    store_id.len() == STORE_ID_CHARS
        && store_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn alias_prefix(store_id: &str) -> String {
    format!("{ALIAS_PREFIX}{store_id}-")
}

fn legacy_alias_for(id: u64) -> String {
    format!("{ALIAS_PREFIX}{id}")
}

fn alias_belongs_to(store_id: &str, alias: &str) -> bool {
    is_valid_store_id(store_id) && alias_item_id(store_id, alias).is_some()
}

fn alias_item_id(store_id: &str, alias: &str) -> Option<u64> {
    let prefix = alias_prefix(store_id);
    let suffix = alias.strip_prefix(&prefix)?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let id = suffix.parse::<u64>().ok()?;
    (id > 0).then_some(id)
}

fn load_manifest(root: &Path) -> Result<Manifest, ClipboardError> {
    let path = root.join(MANIFEST_FILE);
    if !path.exists() {
        return Ok(Manifest::empty_with_new_id());
    }
    let bytes = read_bounded(&path, MAX_MANIFEST_BYTES)?;
    let file: ManifestFile =
        serde_json::from_slice(&bytes).map_err(|_| ClipboardError::CorruptManifest {
            reason: "clipboard manifest is not valid JSON",
        })?;
    if file.version != MANIFEST_VERSION {
        return Err(ClipboardError::CorruptManifest {
            reason: "clipboard manifest version is not supported",
        });
    }
    if !is_valid_store_id(&file.store_id) {
        return Err(ClipboardError::CorruptManifest {
            reason: "clipboard manifest store identifier is invalid",
        });
    }
    if file.aliases.len() > MAX_MANIFEST_ALIASES {
        return Err(ClipboardError::CorruptManifest {
            reason: "clipboard manifest has too many aliases",
        });
    }
    let aliases = file
        .aliases
        .into_iter()
        .filter(|alias| alias_belongs_to(&file.store_id, alias))
        .collect();
    Ok(Manifest {
        store_id: file.store_id,
        aliases,
        present: true,
    })
}

/// A filtered, sealed clipboard history.
pub struct ClipboardStore {
    root: PathBuf,
    backend: Arc<dyn SealBackend>,
    history: ClipboardHistory,
    previews: PreviewCache,
    locked: bool,
    store_id: String,
    manifest: Manifest,
    metadata_present: bool,
    directory_lock: Option<StoreLock>,
    last_memory_sequence: u64,
    expected_replay: Option<(u64, std::time::Instant)>,
    replay_sequence: u64,
    /// Attribution inferred from external state, used only for the next image.
    pending_source: Option<(SourceApp, u64)>,
}

/// Bounded native clipboard read prepared by an unlocked store.
pub struct NativeCaptureRequest {
    policy: CapturePolicy,
    seen: Vec<u64>,
}

impl std::fmt::Debug for NativeCaptureRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativeCaptureRequest")
            .finish_non_exhaustive()
    }
}

impl NativeCaptureRequest {
    /// Read on a worker; `None` means that this generation is already known.
    pub fn read(self) -> Result<Option<ClipboardSnapshot>, ClipboardError> {
        let sequence = crate::native::sequence()?;
        if sequence != 0 && self.seen.contains(&sequence) {
            return Ok(None);
        }
        crate::native::read(Some(&self.policy)).map(Some)
    }
}

impl fmt::Debug for ClipboardStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClipboardStore")
            .field("root", &self.root)
            .field("locked", &self.locked)
            .field("paused", &self.history.is_paused())
            .field("private_mode", &self.history.is_private_mode())
            .field("items", &self.history.len())
            .field("bytes", &self.history.total_bytes())
            .finish_non_exhaustive()
    }
}

impl ClipboardStore {
    /// Open a store backed by an already-open vault.
    ///
    /// Memory-only vaults keep history and metadata entirely in memory; the
    /// requested directory is not accessed. Lock clears memory-only items.
    /// This crate never creates a plaintext fallback.
    pub fn open(
        root: impl AsRef<Path>,
        policy: CapturePolicy,
        vault: Vault,
    ) -> Result<Self, ClipboardError> {
        let status = vault.status();
        let backend = Box::new(VaultBackend::new(vault));
        if status.mode.is_persistent() {
            return Self::open_with_backend(root, policy, backend);
        }
        Ok(Self::open_volatile(root.as_ref(), policy, backend))
    }

    /// Construct a store whose history and payloads are entirely volatile.
    ///
    /// The requested directory is recorded for compatibility but never
    /// accessed, validated, created or locked. This is the only representation
    /// used for a backend that reports an encoded in-memory budget: combining
    /// disk metadata with a transactional volatile vault could lose an evicted
    /// payload if the final metadata write failed after the vault replacement.
    fn open_volatile(root: &Path, policy: CapturePolicy, backend: Box<dyn SealBackend>) -> Self {
        let manifest = Manifest::empty_with_new_id();
        Self {
            root: root.to_owned(),
            locked: backend.is_locked(),
            backend: backend.into(),
            history: ClipboardHistory::new(policy),
            previews: PreviewCache::default(),
            store_id: manifest.store_id.clone(),
            manifest,
            metadata_present: false,
            directory_lock: None,
            last_memory_sequence: 0,
            expected_replay: None,
            replay_sequence: 0,
            pending_source: None,
        }
    }

    /// Open a store with an explicit sealing backend.
    ///
    /// This is the test/embedding constructor. Production code should use
    /// [`ClipboardStore::open`] so payloads use the configured vault.
    ///
    /// A backend that reports [`SealBackend::encoded_memory_limit`] is treated
    /// as volatile: the store is constructed with no directory access, lock or
    /// metadata files, exactly like a memory-only vault. That removes the
    /// mixed disk-metadata/volatile-vault configuration, where a successful
    /// transactional eviction followed by a failed history write could lose a
    /// valid row. Backends without an encoded limit keep the persistent
    /// behavior.
    #[doc(hidden)]
    pub fn open_with_backend(
        root: impl AsRef<Path>,
        policy: CapturePolicy,
        backend: Box<dyn SealBackend>,
    ) -> Result<Self, ClipboardError> {
        let root = root.as_ref();
        if backend.encoded_memory_limit().is_some() {
            return Ok(Self::open_volatile(root, policy, backend));
        }
        if root.exists() && !root.is_dir() {
            return Err(ClipboardError::CorruptHistory {
                reason: "store path exists but is not a directory",
            });
        }
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        let lock = StoreLock::acquire(&root)?;

        let mut manifest = load_manifest(&root)?;
        let loaded = load_history(&root, policy.clone())?;
        let legacy = loaded.metadata_present && loaded.store_id.is_none();
        if legacy && manifest.present {
            return Err(ClipboardError::LegacyLayout {
                reason: "legacy metadata is accompanied by a namespaced manifest",
            });
        }
        let store_id = resolve_store_id(&mut manifest, loaded.store_id.as_deref())?;
        let mut history = loaded.history;
        if !loaded.metadata_present {
            let next_id = manifest
                .max_item_id()
                .map_or(1, |identifier| identifier.saturating_add(1));
            history.reset_next_id(next_id);
        }
        let mut store = Self {
            root,
            backend: backend.into(),
            history,
            previews: PreviewCache::default(),
            locked: false,
            store_id,
            manifest,
            metadata_present: loaded.metadata_present,
            directory_lock: Some(lock),
            last_memory_sequence: 0,
            expected_replay: None,
            replay_sequence: 0,
            pending_source: None,
        };
        if legacy {
            store.migrate_legacy()?;
        }

        let evicted = store.history.set_policy(policy);
        if !evicted.is_empty() {
            store.persist_history(&store.history)?;
            for item in &evicted {
                let alias = store.alias_for(item.id);
                let legacy_alias = legacy_alias_for(item.id);
                store.manifest.aliases.insert(alias.clone());
                store.manifest.present = true;
                if store.backend.delete(&alias).is_ok() {
                    store.manifest.aliases.remove(&alias);
                }
                let _ = store.backend.delete(&legacy_alias);
            }
            let _ = store.persist_manifest();
        }

        // A metadata file written by a migration but lacking its manifest (for
        // example a crash after the metadata commit) can rebuild ownership from
        // the referenced aliases. This only records aliases; it never deletes.
        if store.metadata_present && !store.manifest.present && !store.history.is_empty() {
            for item in store.history.items() {
                let alias = store.alias_for(item.id);
                if alias_belongs_to(&store.store_id, &alias) {
                    store.manifest.aliases.insert(alias);
                }
            }
            store.manifest.present = true;
            let _ = store.persist_manifest();
        }

        store.cleanup_orphans()?;
        Ok(store)
    }

    /// Store root directory, unused when history is memory-only.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether history and sealed payloads are durable across process restarts.
    #[must_use]
    pub fn is_persistent(&self) -> bool {
        self.directory_lock.is_some()
    }

    /// Current non-sensitive state.
    #[must_use]
    pub fn state(&self) -> StoreState {
        StoreState {
            locked: self.is_locked(),
            paused: self.history.is_paused(),
            private_mode: self.history.is_private_mode(),
            items: self.history.len(),
            bytes: self.history.total_bytes(),
        }
    }

    /// Stored metadata, newest-first.
    #[must_use]
    pub fn items(&self) -> &[ClipboardItem] {
        self.history.items()
    }

    /// Metadata for one item.
    #[must_use]
    pub fn item(&self, id: u64) -> Option<&ClipboardItem> {
        self.history.get(id)
    }

    /// Number of entries in the bounded preview cache.
    #[must_use]
    pub fn cached_preview_count(&self) -> usize {
        self.previews.len()
    }

    /// Whether capture and decryption are locked.
    #[must_use]
    pub fn is_locked(&self) -> bool {
        self.locked || self.backend.is_locked()
    }

    /// Observe an external vault/OS lock immediately.
    ///
    /// Call this from an OS lock-event handler so the preview cache is wiped
    /// without waiting for the next store operation. Returns whether the store
    /// is now locked.
    pub fn sync_lock_state(&mut self) -> bool {
        self.sync_lock();
        self.locked
    }

    /// Read and capture the current native selection.
    pub fn capture_current(&mut self, now: u64) -> Result<CaptureReport, ClipboardError> {
        let request = match self.prepare_native_capture() {
            Ok(request) => request,
            Err(reason) => return Ok(CaptureReport::Skipped(reason)),
        };
        match request.read()? {
            Some(snapshot) => self.commit_native_capture(snapshot, now),
            None => Ok(CaptureReport::Duplicate),
        }
    }

    /// Snapshot the capture policy for an off-thread read. Locked, paused and
    /// private stores do not issue a read request.
    pub fn prepare_native_capture(&mut self) -> Result<NativeCaptureRequest, CaptureRejection> {
        self.sync_lock();
        if let Some(reason) = gate_rejection(self.capture_gate()) {
            return Err(reason);
        }
        let mut seen: Vec<u64> = self
            .history
            .items()
            .iter()
            .map(|item| item.sequence)
            .collect();
        seen.push(self.last_memory_sequence);
        seen.push(self.replay_sequence);
        Ok(NativeCaptureRequest {
            policy: self.history.policy().clone(),
            seen,
        })
    }

    /// Commit an observation on the store's owning thread. Rechecks the
    /// current privacy and capture policy before sealing.
    pub fn commit_native_capture(
        &mut self,
        snapshot: ClipboardSnapshot,
        now: u64,
    ) -> Result<CaptureReport, ClipboardError> {
        if self.matches_replayed_text(&snapshot) {
            return Ok(CaptureReport::Duplicate);
        }
        self.capture(snapshot, now)
    }

    #[cfg(test)]
    fn capture_from(
        &mut self,
        now: u64,
        read: impl FnOnce(&CapturePolicy) -> Result<ClipboardSnapshot, ClipboardError>,
    ) -> Result<CaptureReport, ClipboardError> {
        self.sync_lock();
        if let Some(reason) = gate_rejection(self.capture_gate()) {
            return Ok(CaptureReport::Skipped(reason));
        }
        let snapshot = read(self.history.policy())?;
        self.commit_native_capture(snapshot, now)
    }

    /// Mark a shell-owned text write on platforms without a write-side marker.
    /// Suppress only the matching next native offer and its repeated polls.
    pub fn expect_replayed_text(&mut self, text: &str) {
        self.expected_replay = Some((
            text_fingerprint(text),
            std::time::Instant::now() + std::time::Duration::from_secs(2),
        ));
    }

    fn matches_replayed_text(&mut self, snapshot: &ClipboardSnapshot) -> bool {
        if snapshot.sequence != 0 && snapshot.sequence == self.replay_sequence {
            return true;
        }
        self.replay_sequence = 0;
        if let Some((fingerprint, expires)) = self.expected_replay.take()
            && std::time::Instant::now() <= expires
            && matches!(&snapshot.content, crate::SnapshotContent::Text(text)
                if text_fingerprint(text) == fingerprint)
        {
            self.replay_sequence = snapshot.sequence;
            return true;
        }
        false
    }

    fn capture_gate(&self) -> CaptureGate {
        CaptureGate {
            locked: self.locked,
            paused: self.history.is_paused(),
            private_mode: self.history.is_private_mode(),
        }
    }

    /// Capture a snapshot.
    ///
    /// Filtering, sealing and metadata commitment happen in that order. On any
    /// rejection or error no metadata entry, sealed payload or preview entry is
    /// created. A volatile backend that budgets its encoded representation may
    /// require more room than the plaintext history quota; unpinned candidates
    /// are evicted from the candidate until the encoded envelope is estimated
    /// to fit. The replacement itself is transactional in the vault: it seals
    /// first and commits the evictions and insertion only if the exact encoded
    /// budget allows. If it fails, the pre-capture history and manifest are
    /// restored and every stored payload remains intact. Pinned items are never
    /// evicted for this budget.
    pub fn capture(
        &mut self,
        mut snapshot: ClipboardSnapshot,
        now: u64,
    ) -> Result<CaptureReport, ClipboardError> {
        self.sync_lock();

        let mut inferred_source = false;
        if snapshot.format() == crate::ClipboardFormat::Image {
            if snapshot.source.is_none()
                && let Some((source, until)) = self.pending_source.clone()
                && now <= until
            {
                snapshot = snapshot.with_source(source, SourceConfidence::Probable);
                inferred_source = true;
            }
            self.pending_source = None;
        }

        if let FilterOutcome::Reject(rejection) =
            evaluate(&snapshot, self.history.policy(), self.capture_gate())
        {
            return Ok(CaptureReport::Skipped(rejection));
        }
        if snapshot.sequence != 0
            && (snapshot.sequence == self.last_memory_sequence
                || self
                    .items()
                    .iter()
                    .any(|item| item.sequence == snapshot.sequence))
        {
            return Ok(CaptureReport::Duplicate);
        }

        let format = snapshot.format();
        let bytes = snapshot.byte_len();
        let summary = snapshot.content.summary();
        let sequence = snapshot.sequence;
        let source = snapshot.source.clone();
        let confidence = if source.is_some() {
            snapshot.confidence
        } else {
            SourceConfidence::Unknown
        };
        let Some(content) = snapshot.content.into_content() else {
            return Ok(CaptureReport::Skipped(CaptureRejection::ImageUnsupported));
        };

        let mut plaintext = encode_payload(&content);
        // `content` is dropped here and wipes its buffers.
        drop(content);

        let envelope_limit = if format == crate::ClipboardFormat::Image {
            ansa_vault::MAX_CLIPBOARD_SECRET_BYTES
        } else {
            MAX_ENVELOPE_BYTES
        };
        if plaintext.len() > envelope_limit {
            let bytes = plaintext.len();
            wipe_bytes(&mut plaintext);
            return Err(ClipboardError::EnvelopeTooLarge {
                bytes,
                limit: envelope_limit,
            });
        }

        let mut candidate = self.history.clone();
        let draft = ItemDraft {
            format,
            bytes,
            captured_at: now,
            sequence,
            source,
            confidence,
            summary,
        };
        // Windows may publish the same physical image twice: once with the
        // producing process as owner and once as an ownerless flushed object.
        // Reconcile identical bytes instead of adding a second row. This path is
        // image-only and bounded to recent rows so a duplicate text capture
        // never decrypts unrelated metadata.
        if draft.format == crate::ClipboardFormat::Image
            && let Some(existing) = self.identical_copy(&draft, &plaintext, now)
        {
            let new_known = draft
                .source
                .as_ref()
                .filter(|_| draft.confidence != SourceConfidence::Unknown);
            let old_known = existing.source.as_ref();
            let merge = if inferred_source {
                // An inferred owner is a hint, not a second copy: fold an
                // identical observation into the existing row.
                true
            } else {
                match (old_known, new_known) {
                    // A same-source genuine copy is handled below so it
                    // increments the source copy count. Different sources stay
                    // separate.
                    (Some(_), Some(_)) => false,
                    (Some(_), None) => now.saturating_sub(existing.captured_at) <= 10,
                    (None, Some(_)) => true,
                    (None, None) => false,
                }
            };
            if merge {
                let (source, confidence) = if inferred_source && existing.source.is_some() {
                    (existing.source.clone(), existing.confidence)
                } else if new_known.is_some() {
                    (draft.source.clone(), draft.confidence)
                } else {
                    (existing.source.clone(), existing.confidence)
                };
                wipe_bytes(&mut plaintext);
                let item = candidate.reconcile_copy(existing.id, source, confidence, sequence)?;
                let evicted = candidate.prune_expired(now);
                self.persist_history(&candidate)?;
                self.history = candidate;
                if !self.is_persistent() {
                    self.last_memory_sequence = sequence;
                }
                self.delete_evicted_payloads(&evicted);
                return Ok(CaptureReport::Stored(CaptureRecord {
                    item,
                    evicted: evicted.into_iter().map(|item| item.id).collect(),
                }));
            }
        }
        if let Some(id) = self.same_source_copy(&draft, &plaintext) {
            wipe_bytes(&mut plaintext);
            let item = candidate.record_copy(id, now, Some(sequence))?;
            let evicted = candidate.prune_expired(now);
            self.persist_history(&candidate)?;
            self.history = candidate;
            if !self.is_persistent() {
                self.last_memory_sequence = sequence;
            }
            self.delete_evicted_payloads(&evicted);
            return Ok(CaptureReport::Stored(CaptureRecord {
                item,
                evicted: evicted.into_iter().map(|item| item.id).collect(),
            }));
        }
        let inserted = match candidate.insert(draft, now) {
            Ok(inserted) => inserted,
            Err(HistoryError::DuplicateSequence) => {
                wipe_bytes(&mut plaintext);
                return Ok(CaptureReport::Duplicate);
            }
            Err(HistoryError::QuotaExhausted) => {
                wipe_bytes(&mut plaintext);
                return Ok(CaptureReport::Skipped(CaptureRejection::QuotaExhausted));
            }
            Err(error) => {
                wipe_bytes(&mut plaintext);
                return Err(error.into());
            }
        };

        let alias = self.alias_for(inserted.item.id);
        let mut evicted = inserted.evicted;
        let memory_limit = self.backend.encoded_memory_limit();
        // The embedding API may wrap a backend whose encoded budget appears
        // only after open. A persistent store must not enter the transactional
        // volatile path: it would pre-commit reduced metadata and let the vault
        // remove victims before the final history write can still fail. Reject
        // before any metadata or payload mutation.
        if memory_limit.is_some() && self.is_persistent() {
            wipe_bytes(&mut plaintext);
            return Err(ClipboardError::InvalidArgument {
                reason: "a persistent clipboard store cannot switch to a volatile encoded budget after open",
            });
        }
        if let Some(limit) = memory_limit
            && !self.evict_for_encoded_memory(
                &mut candidate,
                inserted.item.id,
                plaintext.len(),
                limit,
                &mut evicted,
            )
        {
            wipe_bytes(&mut plaintext);
            return Ok(CaptureReport::Skipped(CaptureRejection::QuotaExhausted));
        }
        let victim_aliases: Vec<String> =
            evicted.iter().map(|item| self.alias_for(item.id)).collect();

        let mut manifest = self.manifest.clone();
        let referenced: BTreeSet<String> = candidate
            .items()
            .iter()
            .map(|item| self.alias_for(item.id))
            .collect();
        manifest.insert(alias.clone(), &referenced);
        manifest.present = true;

        // State to restore if a volatile replacement fails after the reduced
        // metadata pre-commit below. Cloning metadata is cheap; no payload is
        // copied.
        let previous_history = self.history.clone();
        let previous_manifest = self.manifest.clone();
        let previous_metadata_present = self.metadata_present;

        // A volatile backend removes evicted payloads as part of the
        // replacement. Commit the reduced metadata and victim tombstones first:
        // a crash after the replacement but before the full candidate commit
        // must not leave live rows whose ciphertext is already gone. Unlike the
        // old protocol, no payload is deleted here; `seal_replacing` performs
        // the removals atomically with the insertion, or not at all.
        let precommit = memory_limit.is_some() && !evicted.is_empty();
        if precommit {
            let mut reduced = candidate.clone();
            reduced.remove(inserted.item.id);
            // Tombstones let cleanup reconcile a crash between the reduced
            // history commit and the replacement.
            for victim in &victim_aliases {
                manifest.aliases.insert(victim.clone());
            }
            if let Err(error) = self.persist_manifest_value(&manifest) {
                wipe_bytes(&mut plaintext);
                return Err(error);
            }
            if let Err(error) = self.persist_history(&reduced) {
                self.restore_capture_metadata(
                    previous_history.clone(),
                    previous_manifest.clone(),
                    previous_metadata_present,
                );
                wipe_bytes(&mut plaintext);
                return Err(error);
            }
            self.history = reduced;
            self.manifest = manifest.clone();
            self.metadata_present = true;
        }

        // Record ownership before the sealed payload can exist, so a crash
        // cannot leave a clipboard seal that no manifest claims. The precommit
        // path already committed this manifest (with victim tombstones).
        if !precommit && let Err(error) = self.persist_manifest_value(&manifest) {
            self.restore_capture_metadata(
                previous_history.clone(),
                previous_manifest.clone(),
                previous_metadata_present,
            );
            wipe_bytes(&mut plaintext);
            return Err(error);
        }

        let sealed = match memory_limit {
            // The volatile vault applies the replacement transactionally:
            // new payload seal, exact encoded-budget check, then map mutation.
            Some(_) => {
                let victim_refs: Vec<&str> = victim_aliases.iter().map(String::as_str).collect();
                self.backend
                    .seal_replacing(&alias, &plaintext, &victim_refs)
            }
            // File-backed backends have no volatile encoded budget. Keep the
            // established seal-then-delete-after-commit protocol.
            None => self.backend.seal(&alias, &plaintext),
        };
        wipe_bytes(&mut plaintext);
        if let Err(error) = sealed {
            // The replacement was rejected before mutating the vault. Restore
            // the pre-capture metadata in memory and on disk; every prior row
            // and payload remains intact.
            self.restore_capture_metadata(
                previous_history,
                previous_manifest,
                previous_metadata_present,
            );
            self.sync_lock();
            if memory_limit.is_some() && quota_exhausted(&error) {
                return Ok(CaptureReport::Skipped(CaptureRejection::QuotaExhausted));
            }
            return Err(error);
        }

        if let Err(error) = self.persist_history(&candidate) {
            // Remove the just-written payload so a failed metadata commit does
            // not leave a hidden entry behind. Keep the manifest tombstone if
            // deletion fails; cleanup will retry it later. A pre-committed
            // reduced history stays authoritative: the victims were removed by
            // the successful replacement and must not be resurrected.
            if self.backend.delete(&alias).is_ok() {
                self.manifest.aliases.remove(&alias);
            }
            if precommit {
                for victim in &victim_aliases {
                    self.manifest.aliases.remove(victim);
                }
            }
            let _ = self.persist_manifest();
            return Err(error);
        }

        self.history = candidate;
        self.manifest = manifest;
        self.metadata_present = true;
        if !self.is_persistent() {
            self.last_memory_sequence = sequence;
        }

        if memory_limit.is_some() {
            // `seal_replacing` already removed every victim alias in the same
            // transaction. Drop their tombstones and best-effort legacy
            // aliases; a failed legacy delete is harmless to history.
            for item in &evicted {
                let _ = self.backend.delete(&legacy_alias_for(item.id));
                self.previews.remove(item.id);
            }
            if precommit {
                for victim in &victim_aliases {
                    self.manifest.aliases.remove(victim);
                }
                let _ = self.persist_manifest();
            }
        } else {
            // Metadata is committed first; deleting evicted ciphertext is
            // best-effort. A failed delete stays in the manifest as a
            // tombstone.
            self.delete_evicted_payloads(&evicted);
        }

        Ok(CaptureReport::Stored(CaptureRecord {
            item: inserted.item,
            evicted: evicted.into_iter().map(|item| item.id).collect(),
        }))
    }

    fn identical_copy(&self, draft: &ItemDraft, payload: &[u8], now: u64) -> Option<ClipboardItem> {
        let matches = || {
            self.items()
                .iter()
                .filter(|item| {
                    now.saturating_sub(item.captured_at) <= 10
                        && item.format == draft.format
                        && item.bytes == draft.bytes
                        && item.summary == draft.summary
                })
                .filter_map(|item| {
                    let mut original = self.backend.open(&self.alias_for(item.id)).ok()?;
                    let equal = original == payload;
                    wipe_bytes(&mut original);
                    equal.then(|| item.clone())
                })
        };
        // Prefer a known source when an ownerless flush follows it. Items are
        // newest-first, so this picks the most recent attributed match.
        matches()
            .find(|item| item.source.is_some())
            .or_else(|| matches().next())
    }

    fn same_source_copy(&self, draft: &ItemDraft, payload: &[u8]) -> Option<u64> {
        let source = draft
            .source
            .as_ref()
            .filter(|_| draft.confidence != SourceConfidence::Unknown)?;
        self.items()
            .iter()
            .filter(|item| {
                item.format == draft.format
                    && item.bytes == draft.bytes
                    && item.summary == draft.summary
                    && item.confidence != SourceConfidence::Unknown
                    && item
                        .source
                        .as_ref()
                        .is_some_and(|app| app.same_application(source))
            })
            .find_map(|item| {
                let mut original = self.backend.open(&self.alias_for(item.id)).ok()?;
                let matches = original == payload;
                wipe_bytes(&mut original);
                matches.then_some(item.id)
            })
    }

    fn delete_evicted_payloads(&mut self, evicted: &[ClipboardItem]) {
        for item in evicted {
            let alias = self.alias_for(item.id);
            self.manifest.aliases.insert(alias.clone());
            self.manifest.present = true;
            if self.backend.delete(&alias).is_ok() {
                self.manifest.aliases.remove(&alias);
            }
            let _ = self.backend.delete(&legacy_alias_for(item.id));
            self.previews.remove(item.id);
        }
        if !evicted.is_empty() {
            let _ = self.persist_manifest();
        }
    }

    /// Evict the oldest unpinned rows until the encoded in-memory total fits.
    ///
    /// Returns `false` when the newly inserted row itself had to be evicted, in
    /// which case the capture is rejected and the candidate is discarded.
    fn evict_for_encoded_memory(
        &self,
        candidate: &mut ClipboardHistory,
        new_id: u64,
        new_plaintext_len: usize,
        limit: usize,
        evicted: &mut Vec<ClipboardItem>,
    ) -> bool {
        loop {
            let Some(total) = self.encoded_memory_total(candidate, new_id, new_plaintext_len)
            else {
                // A backend that publishes a limit must publish a cost. Without
                // an estimate, do not evict speculatively.
                return true;
            };
            if total <= limit {
                return true;
            }
            let Some(victim) = candidate
                .items()
                .iter()
                .filter(|item| !item.pinned)
                .min_by_key(|item| (item.captured_at, item.id))
            else {
                return candidate.get(new_id).is_some();
            };
            let id = victim.id;
            let Some(removed) = candidate.remove(id) else {
                return candidate.get(new_id).is_some();
            };
            evicted.push(removed);
            if id == new_id {
                return false;
            }
        }
    }

    /// Estimated encoded in-memory size of every candidate row.
    fn encoded_memory_total(
        &self,
        history: &ClipboardHistory,
        new_id: u64,
        new_plaintext_len: usize,
    ) -> Option<usize> {
        let mut total = 0usize;
        for item in history.items() {
            let plaintext_len = if item.id == new_id {
                new_plaintext_len
            } else {
                envelope_len(item)
            };
            let cost = self
                .backend
                .encoded_memory_cost(&self.alias_for(item.id), plaintext_len)?;
            total = total.saturating_add(cost);
        }
        Some(total)
    }

    /// Explicitly decrypt one item for preview or search.
    pub fn decrypt_item(&mut self, id: u64) -> Result<DecryptedItem, ClipboardError> {
        self.validate_unlocked()?;
        let item = self
            .history
            .get(id)
            .cloned()
            .ok_or(ClipboardError::ItemNotFound)?;
        let content = match open_content(self.backend.as_ref(), &self.alias_for(id), item.format) {
            Ok(content) => content,
            Err(error) => {
                self.sync_lock();
                return Err(error);
            }
        };
        Ok(DecryptedItem { item, content })
    }

    /// Prepare a job that opens and downsizes a selected image off the UI thread.
    /// Discard the result if the view or privacy state changes while it runs.
    pub fn image_preview_job(
        &mut self,
        id: u64,
    ) -> Result<impl FnOnce() -> Option<image::RgbaImage> + Send + 'static, ClipboardError> {
        self.validate_unlocked()?;
        if self.history.is_private_mode() {
            return Err(ClipboardError::Locked);
        }
        let item = self.history.get(id).ok_or(ClipboardError::ItemNotFound)?;
        if item.format != crate::ClipboardFormat::Image {
            return Err(ClipboardError::InvalidArgument {
                reason: "expected an image item",
            });
        }
        let backend = Arc::clone(&self.backend);
        let alias = self.alias_for(id);
        Ok(move || {
            open_content(backend.as_ref(), &alias, crate::ClipboardFormat::Image)
                .ok()?
                .image_preview_rgba()
        })
    }

    /// Return a bounded preview and cache it until lock.
    pub fn preview(&mut self, id: u64, max_chars: usize) -> Result<String, ClipboardError> {
        let decrypted = self.decrypt_item(id)?;
        let max_chars = max_chars.clamp(1, MAX_PREVIEW_CHARS);
        let preview = decrypted.content.preview(max_chars);
        self.previews.insert(id, preview.clone());
        Ok(preview)
    }

    /// Lock capture and decryption and wipe the preview cache.
    pub fn lock(&mut self) {
        self.locked = true;
        self.backend.lock();
        self.wipe_locked_memory();
    }

    /// Unlock and rebuild the metadata index from disk.
    ///
    /// Paused and private-mode session flags are preserved. Captures are never
    /// replayed, so entries are not duplicated. A native vault may prompt;
    /// call only in response to an explicit unlock action.
    pub fn unlock(&mut self) -> Result<(), ClipboardError> {
        let authorization = self.backend.try_unlock();
        self.finish_unlock(authorization)
    }

    /// Unlock an explicitly passphrase-backed vault and reload sealed history.
    pub fn unlock_with_passphrase(&mut self, passphrase: &[u8]) -> Result<(), ClipboardError> {
        let authorization = self.backend.unlock_with_passphrase(passphrase);
        self.finish_unlock(authorization)
    }

    fn finish_unlock(
        &mut self,
        authorization: Result<(), ClipboardError>,
    ) -> Result<(), ClipboardError> {
        if let Err(error) = authorization {
            self.lock();
            return Err(error);
        }
        self.previews.clear();
        self.locked = self.backend.is_locked();
        if self.locked {
            return Err(ClipboardError::Locked);
        }
        if let Err(error) = self.reload_from_disk() {
            self.locked = true;
            self.backend.lock();
            return Err(error);
        }
        Ok(())
    }

    /// Rebuild the metadata index from disk without changing lock state.
    pub fn reload_index(&mut self) -> Result<(), ClipboardError> {
        self.validate_unlocked()?;
        self.previews.clear();
        self.reload_from_disk()
    }

    /// Pause capture. Stored items are untouched.
    ///
    /// Session-only; persist the user's choice in settings and re-apply after
    /// reopening the store.
    pub fn pause(&mut self) {
        self.history.pause();
    }

    /// Resume capture.
    pub fn resume(&mut self) {
        self.history.resume();
    }

    /// Enable or disable private mode.
    ///
    /// Session-only; persist the user's choice in settings and re-apply after
    /// reopening the store.
    pub fn set_private_mode(&mut self, enabled: bool) {
        self.history.set_private_mode(enabled);
    }

    /// Replace the capture policy and delete payloads for evicted entries.
    pub fn update_policy(&mut self, policy: CapturePolicy) -> Result<Vec<u64>, ClipboardError> {
        self.validate_unlocked()?;
        let mut candidate = self.history.clone();
        let evicted = candidate.set_policy(policy);
        self.persist_history(&candidate)?;
        self.history = candidate;
        let mut manifest_changed = false;
        for item in &evicted {
            let alias = self.alias_for(item.id);
            self.manifest.aliases.insert(alias.clone());
            self.manifest.present = true;
            manifest_changed = true;
            if self.backend.delete(&alias).is_ok() {
                self.manifest.aliases.remove(&alias);
            }
            let _ = self.backend.delete(&legacy_alias_for(item.id));
            self.previews.remove(item.id);
        }
        if manifest_changed {
            let _ = self.persist_manifest();
        }
        Ok(evicted.into_iter().map(|item| item.id).collect())
    }

    /// Attribute the next ownerless image to `source` until `until`.
    ///
    /// Snipping Tool's capture overlay is foreground while the region is
    /// selected, but Windows can clear clipboard ownership before the image is
    /// observed. The overlay check is a bounded heuristic, not proof.
    pub fn expect_source(&mut self, source: SourceApp, until: u64) {
        self.pending_source = Some((source, until));
    }

    /// Update only the metadata after a successful copy from history.
    pub fn record_copy(&mut self, id: u64, now: u64) -> Result<u64, ClipboardError> {
        self.validate_unlocked()?;
        let mut candidate = self.history.clone();
        let item = candidate.record_copy(id, now, None)?;
        self.persist_history(&candidate)?;
        self.history = candidate;
        Ok(item.copy_count)
    }

    /// Pin or unpin an item.
    pub fn set_pinned(&mut self, id: u64, pinned: bool) -> Result<bool, ClipboardError> {
        self.validate_unlocked()?;
        let mut candidate = self.history.clone();
        if !candidate.set_pinned(id, pinned) {
            return Ok(false);
        }
        self.persist_history(&candidate)?;
        self.history = candidate;
        Ok(true)
    }

    /// Delete one item and its sealed payload, including the legacy
    /// `ansa-clip-<id>` alias if a migration left one behind.
    ///
    /// The metadata commit is authoritative. If ciphertext deletion fails, the
    /// alias remains in the ownership manifest as a tombstone and is retried by
    /// a later non-empty-history cleanup or an explicit [`Self::clear_all`].
    pub fn delete_item(&mut self, id: u64) -> Result<bool, ClipboardError> {
        self.validate_unlocked()?;
        let mut candidate = self.history.clone();
        if candidate.remove(id).is_none() {
            return Ok(false);
        }
        self.persist_history(&candidate)?;
        self.history = candidate;
        self.previews.remove(id);
        let alias = self.alias_for(id);
        self.manifest.aliases.insert(alias.clone());
        self.manifest.present = true;
        if self.backend.delete(&alias).is_ok() {
            self.manifest.aliases.remove(&alias);
        }
        let _ = self.backend.delete(&legacy_alias_for(id));
        let _ = self.persist_manifest();
        Ok(true)
    }

    /// Delete every item and sealed payload, including pinned items and legacy
    /// `ansa-clip-<id>` aliases.
    ///
    /// This is an explicit destructive operation. It also sweeps every alias in
    /// the ownership manifest, including tombstones left by earlier failed
    /// deletes. A failed payload delete leaves its tombstone in the manifest.
    pub fn clear_all(&mut self) -> Result<usize, ClipboardError> {
        self.validate_unlocked()?;
        let mut candidate = self.history.clone();
        let removed = candidate.clear();
        let mut alias_set: BTreeSet<String> = self.manifest.aliases.clone();
        let mut legacy_aliases = Vec::with_capacity(removed.len());
        for item in &removed {
            alias_set.insert(self.alias_for(item.id));
            legacy_aliases.push(legacy_alias_for(item.id));
        }
        for alias in &alias_set {
            self.manifest.aliases.insert(alias.clone());
        }
        self.manifest.present = true;
        self.persist_history(&candidate)?;
        self.history = candidate;
        self.metadata_present = true;
        self.previews.clear();
        for alias in alias_set {
            if self.backend.delete(&alias).is_ok() {
                self.manifest.aliases.remove(&alias);
            }
        }
        for alias in legacy_aliases {
            let _ = self.backend.delete(&alias);
        }
        let _ = self.persist_manifest();
        Ok(removed.len())
    }

    fn validate_unlocked(&mut self) -> Result<(), ClipboardError> {
        self.sync_lock();
        if self.locked {
            Err(ClipboardError::Locked)
        } else {
            Ok(())
        }
    }

    fn sync_lock(&mut self) {
        if self.backend.is_locked() {
            self.locked = true;
            self.wipe_locked_memory();
        }
    }

    fn wipe_locked_memory(&mut self) {
        self.previews.clear();
        self.expected_replay = None;
        self.replay_sequence = 0;
        self.pending_source = None;
        if !self.is_persistent() {
            self.history.clear();
            self.manifest.aliases.clear();
            self.metadata_present = false;
        }
    }

    fn reload_from_disk(&mut self) -> Result<(), ClipboardError> {
        if !self.is_persistent() {
            return Ok(());
        }
        let paused = self.history.is_paused();
        let private_mode = self.history.is_private_mode();
        let policy = self.history.policy().clone();
        let loaded = load_history(&self.root, policy.clone())?;
        if let Some(stored_id) = loaded.store_id.as_deref()
            && stored_id != self.store_id
        {
            return Err(ClipboardError::CorruptHistory {
                reason: "metadata store identifier does not match the manifest",
            });
        }
        let mut history = loaded.history;
        if !loaded.metadata_present {
            let next_id = self
                .manifest
                .max_item_id()
                .map_or(1, |identifier| identifier.saturating_add(1));
            history.reset_next_id(next_id);
        }
        let evicted = history.set_policy(policy);
        history.set_private_mode(private_mode);
        if paused {
            history.pause();
        } else {
            history.resume();
        }
        self.metadata_present = loaded.metadata_present;
        if !evicted.is_empty() {
            self.persist_history(&history)?;
            for item in &evicted {
                let alias = self.alias_for(item.id);
                self.manifest.aliases.insert(alias.clone());
                self.manifest.present = true;
                if self.backend.delete(&alias).is_ok() {
                    self.manifest.aliases.remove(&alias);
                }
                let _ = self.backend.delete(&legacy_alias_for(item.id));
                self.previews.remove(item.id);
            }
            let _ = self.persist_manifest();
        }
        self.history = history;
        self.cleanup_orphans()?;
        Ok(())
    }

    /// Restore the metadata observed before a capture attempt.
    ///
    /// Volatile stores have nothing to write and never pre-commit reduced
    /// history. A persistent store rewrites the previous history and manifest,
    /// or removes the files this attempt created when none existed before.
    /// Payloads are never touched here. The rollback writes are best-effort: if
    /// they fail, the last successfully committed persistent metadata remains
    /// for recovery. A persistent store never enters the transactional volatile
    /// path, so this cannot delete a payload after the vault replaced it.
    fn restore_capture_metadata(
        &mut self,
        history: ClipboardHistory,
        manifest: Manifest,
        metadata_present: bool,
    ) {
        self.history = history;
        self.manifest = manifest;
        self.metadata_present = metadata_present;
        if !self.is_persistent() {
            return;
        }
        if metadata_present {
            let _ = self.persist_history(&self.history);
        } else {
            let _ = fs::remove_file(self.metadata_path());
        }
        if self.manifest.present {
            let _ = self.persist_manifest();
        } else {
            let _ = fs::remove_file(self.manifest_path());
        }
    }

    fn persist_history(&self, history: &ClipboardHistory) -> Result<(), ClipboardError> {
        if !self.is_persistent() {
            return Ok(());
        }
        let metadata = HistoryMetadata {
            version: METADATA_VERSION,
            store_id: Some(self.store_id.clone()),
            next_id: history.next_id(),
            items: history.items().to_vec(),
        };
        let bytes = serde_json::to_vec(&metadata).map_err(|_| ClipboardError::CorruptHistory {
            reason: "clipboard metadata could not be encoded",
        })?;
        if bytes.len() > MAX_METADATA_BYTES {
            return Err(ClipboardError::MetadataTooLarge {
                limit: MAX_METADATA_BYTES,
            });
        }
        atomic_write(&self.root, &self.metadata_path(), &bytes)
    }

    fn persist_manifest(&self) -> Result<(), ClipboardError> {
        self.persist_manifest_value(&self.manifest)
    }

    fn persist_manifest_value(&self, manifest: &Manifest) -> Result<(), ClipboardError> {
        if !self.is_persistent() {
            return Ok(());
        }
        if !manifest.present && manifest.aliases.is_empty() {
            return Ok(());
        }
        let file = ManifestFile {
            version: MANIFEST_VERSION,
            store_id: manifest.store_id.clone(),
            aliases: manifest.aliases.iter().cloned().collect(),
        };
        let bytes = serde_json::to_vec(&file).map_err(|_| ClipboardError::CorruptManifest {
            reason: "clipboard manifest could not be encoded",
        })?;
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ClipboardError::MetadataTooLarge {
                limit: MAX_MANIFEST_BYTES,
            });
        }
        atomic_write(&self.root, &self.manifest_path(), &bytes)
    }

    fn metadata_path(&self) -> PathBuf {
        self.root.join(METADATA_FILE)
    }

    fn manifest_path(&self) -> PathBuf {
        self.root.join(MANIFEST_FILE)
    }

    fn alias_for(&self, id: u64) -> String {
        format!("{}{}", alias_prefix(&self.store_id), id)
    }

    /// Migrate a pre-namespace store to the current alias layout.
    ///
    /// All old payloads are decrypted in a preflight pass before any write. New
    /// aliases are then written, metadata is committed, and only afterwards are
    /// the old aliases deleted. A decryption failure leaves every old file
    /// untouched; a write failure rolls back the new aliases. If the metadata
    /// commit succeeds but manifest or old-alias cleanup fails, the store is
    /// still usable and the next open rebuilds the manifest / explicit
    /// delete-clear paths clean the leftovers.
    fn migrate_legacy(&mut self) -> Result<(), ClipboardError> {
        let items = self.history.items().to_vec();

        for item in &items {
            match self.backend.open(&legacy_alias_for(item.id)) {
                Ok(mut plaintext) => {
                    let decoded = decode_payload(&plaintext);
                    let usable = decoded
                        .as_ref()
                        .is_ok_and(|content| content.format() == item.format);
                    drop(decoded);
                    wipe_bytes(&mut plaintext);
                    if !usable {
                        return Err(ClipboardError::LegacyLayout {
                            reason: "a legacy clipboard item is not a usable payload",
                        });
                    }
                }
                Err(_) => {
                    return Err(ClipboardError::LegacyLayout {
                        reason: "a legacy clipboard item could not be decrypted",
                    });
                }
            }
        }

        let mut written: Vec<String> = Vec::with_capacity(items.len());
        for item in &items {
            let mut plaintext = match self.backend.open(&legacy_alias_for(item.id)) {
                Ok(plaintext) => plaintext,
                Err(_) => {
                    for alias in &written {
                        let _ = self.backend.delete(alias);
                    }
                    return Err(ClipboardError::LegacyLayout {
                        reason: "a legacy clipboard item could not be decrypted",
                    });
                }
            };
            let alias = self.alias_for(item.id);
            let sealed = self.backend.seal(&alias, &plaintext);
            wipe_bytes(&mut plaintext);
            if let Err(error) = sealed {
                for alias in &written {
                    let _ = self.backend.delete(alias);
                }
                return Err(error);
            }
            written.push(alias);
        }

        if let Err(error) = self.persist_history(&self.history) {
            for alias in &written {
                let _ = self.backend.delete(alias);
            }
            return Err(error);
        }
        self.metadata_present = true;

        for alias in &written {
            self.manifest.aliases.insert(alias.clone());
        }
        self.manifest.present = true;
        let _ = self.persist_manifest();

        for item in &items {
            let _ = self.backend.delete(&legacy_alias_for(item.id));
        }
        Ok(())
    }

    /// Remove only aliases that this store's manifest proves it owns, that the
    /// metadata no longer references, and only while the metadata exists and is
    /// non-empty. A missing or empty history is never treated as "delete all".
    fn cleanup_orphans(&mut self) -> Result<(), ClipboardError> {
        if !self.metadata_present || self.history.is_empty() || !self.manifest.present {
            return Ok(());
        }
        let referenced: BTreeSet<String> = self
            .history
            .items()
            .iter()
            .map(|item| self.alias_for(item.id))
            .collect();
        let candidates: Vec<String> = self
            .manifest
            .aliases
            .iter()
            .filter(|alias| !referenced.contains(*alias))
            .cloned()
            .collect();
        let mut changed = false;
        for alias in candidates {
            if !alias_belongs_to(&self.store_id, &alias) {
                self.manifest.aliases.remove(&alias);
                changed = true;
                continue;
            }
            if self.backend.delete(&alias).is_ok() {
                self.manifest.aliases.remove(&alias);
                changed = true;
            }
        }
        if changed {
            let _ = self.persist_manifest();
        }
        Ok(())
    }
}

impl Drop for ClipboardStore {
    fn drop(&mut self) {
        self.previews.clear();
        self.locked = true;
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryMetadata {
    version: u32,
    /// Store namespace that owns the sealed aliases. Missing in metadata
    /// written before store identification existed; the manifest supplies it in
    /// that case.
    #[serde(default)]
    store_id: Option<String>,
    next_id: u64,
    items: Vec<ClipboardItem>,
}

struct LoadedHistory {
    history: ClipboardHistory,
    metadata_present: bool,
    store_id: Option<String>,
}

fn resolve_store_id(
    manifest: &mut Manifest,
    metadata_store_id: Option<&str>,
) -> Result<String, ClipboardError> {
    if let Some(stored_id) = metadata_store_id {
        if !is_valid_store_id(stored_id) {
            return Err(ClipboardError::CorruptHistory {
                reason: "metadata store identifier is invalid",
            });
        }
        if manifest.present && manifest.store_id != stored_id {
            return Err(ClipboardError::CorruptHistory {
                reason: "metadata store identifier does not match the manifest",
            });
        }
        if !manifest.present {
            manifest.store_id = stored_id.to_owned();
        }
    }
    Ok(manifest.store_id.clone())
}

fn load_history(root: &Path, policy: CapturePolicy) -> Result<LoadedHistory, ClipboardError> {
    let path = root.join(METADATA_FILE);
    if !path.exists() {
        return Ok(LoadedHistory {
            history: ClipboardHistory::new(policy),
            metadata_present: false,
            store_id: None,
        });
    }
    let bytes = read_bounded(&path, MAX_METADATA_BYTES)?;
    let metadata: HistoryMetadata =
        serde_json::from_slice(&bytes).map_err(|_| ClipboardError::CorruptHistory {
            reason: "clipboard metadata is not valid JSON",
        })?;
    if metadata.version != METADATA_VERSION {
        return Err(ClipboardError::CorruptHistory {
            reason: "clipboard metadata version is not supported",
        });
    }
    let history = ClipboardHistory::from_stored(policy, metadata.next_id, metadata.items)?;
    Ok(LoadedHistory {
        history,
        metadata_present: true,
        store_id: metadata.store_id,
    })
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, ClipboardError> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if length > limit as u64 {
        return Err(ClipboardError::MetadataTooLarge { limit });
    }
    let mut bytes = Vec::with_capacity(length as usize);
    let mut limited = file.take(limit as u64 + 1);
    limited.read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(ClipboardError::MetadataTooLarge { limit });
    }
    Ok(bytes)
}

fn temp_name() -> String {
    // A process id and a per-process counter are not unique across a restart:
    // a reused pid can collide with a stale temp file left by a crash. Add a
    // random suffix so a stale file cannot block the next atomic write.
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(counter);
    hasher.write_u32(std::process::id());
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos()),
    );
    format!(
        "{TEMP_PREFIX}{}-{counter}-{:016x}",
        std::process::id(),
        hasher.finish()
    )
}

fn atomic_write(directory: &Path, target: &Path, bytes: &[u8]) -> Result<(), ClipboardError> {
    let temp = directory.join(temp_name());

    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    Ok(result?)
}

/// Whether a sealing failure is a volatile quota rejection rather than an I/O,
/// lock or crypto failure.
fn quota_exhausted(error: &ClipboardError) -> bool {
    matches!(
        error,
        ClipboardError::Vault(VaultError::LimitExceeded { kind, .. })
            if matches!(*kind, "memory-only encoded secret bytes" | "stored secrets")
    )
}

/// Envelope length for an already stored row, derived from content-free
/// metadata.
fn envelope_len(item: &ClipboardItem) -> usize {
    let header = match item.summary {
        ItemSummary::FileList { files } => 6usize
            .saturating_add(4)
            .saturating_add(files.saturating_mul(4)),
        ItemSummary::Image { .. } => 14,
        ItemSummary::Text { .. } => 6,
    };
    item.bytes.saturating_add(header)
}

fn encode_payload(content: &ClipboardContent) -> Vec<u8> {
    let mut output = Vec::with_capacity(content.byte_len() + 16);
    output.extend_from_slice(ENVELOPE_MAGIC);
    output.push(ENVELOPE_VERSION);
    match content {
        ClipboardContent::Text(value) => {
            output.push(FORMAT_TEXT);
            output.extend_from_slice(value.as_bytes());
        }
        ClipboardContent::FileList(paths) => {
            output.push(FORMAT_FILE_LIST);
            output.extend_from_slice(&(paths.len() as u32).to_le_bytes());
            for path in paths {
                output.extend_from_slice(&(path.len() as u32).to_le_bytes());
                output.extend_from_slice(path.as_bytes());
            }
        }
        ClipboardContent::Image {
            bytes,
            encoding,
            width,
            height,
        } => {
            output.push(match encoding {
                crate::ImageEncoding::Png => FORMAT_IMAGE,
                crate::ImageEncoding::Dib => FORMAT_DIB,
                crate::ImageEncoding::DibV5 => FORMAT_DIB_V5,
            });
            output.extend_from_slice(&width.to_le_bytes());
            output.extend_from_slice(&height.to_le_bytes());
            output.extend_from_slice(bytes);
        }
    }
    output
}

fn text_fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::hash::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn open_content(
    backend: &dyn SealBackend,
    alias: &str,
    format: crate::ClipboardFormat,
) -> Result<ClipboardContent, ClipboardError> {
    let mut plaintext = backend.open(alias)?;
    let content = decode_payload(&plaintext);
    wipe_bytes(&mut plaintext);
    let content = content?;
    if content.format() != format {
        return Err(ClipboardError::CorruptHistory {
            reason: "sealed payload format does not match metadata",
        });
    }
    Ok(content)
}

fn decode_payload(bytes: &[u8]) -> Result<ClipboardContent, ClipboardError> {
    if bytes.len() < 6 || &bytes[..4] != ENVELOPE_MAGIC {
        return Err(ClipboardError::MalformedPayload {
            reason: "envelope header is missing or invalid",
        });
    }
    if bytes[4] != ENVELOPE_VERSION {
        return Err(ClipboardError::MalformedPayload {
            reason: "envelope version is not supported",
        });
    }
    match bytes[5] {
        FORMAT_TEXT => {
            let value =
                std::str::from_utf8(&bytes[6..]).map_err(|_| ClipboardError::MalformedPayload {
                    reason: "text is not valid UTF-8",
                })?;
            Ok(ClipboardContent::Text(value.to_owned()))
        }
        FORMAT_FILE_LIST => {
            let mut offset = 6usize;
            let count = read_u32(bytes, &mut offset)? as usize;
            if count > MAX_FILE_ENTRIES {
                return Err(ClipboardError::MalformedPayload {
                    reason: "file list is too long",
                });
            }
            let mut paths = Vec::with_capacity(count);
            for _ in 0..count {
                let length = read_u32(bytes, &mut offset)? as usize;
                let end = offset
                    .checked_add(length)
                    .ok_or(ClipboardError::MalformedPayload {
                        reason: "file path length overflowed",
                    })?;
                let slice = bytes
                    .get(offset..end)
                    .ok_or(ClipboardError::MalformedPayload {
                        reason: "file path is truncated",
                    })?;
                let path =
                    std::str::from_utf8(slice).map_err(|_| ClipboardError::MalformedPayload {
                        reason: "file path is not valid UTF-8",
                    })?;
                paths.push(path.to_owned());
                offset = end;
            }
            if offset != bytes.len() {
                return Err(ClipboardError::MalformedPayload {
                    reason: "file list has trailing bytes",
                });
            }
            Ok(ClipboardContent::FileList(paths))
        }
        format @ (FORMAT_IMAGE | FORMAT_DIB | FORMAT_DIB_V5) => {
            let mut offset = 6usize;
            let width = read_u32(bytes, &mut offset)?;
            let height = read_u32(bytes, &mut offset)?;
            if width == 0 || height == 0 {
                return Err(ClipboardError::MalformedPayload {
                    reason: "image dimensions are zero",
                });
            }
            let bytes = bytes
                .get(offset..)
                .filter(|value| !value.is_empty())
                .ok_or(ClipboardError::MalformedPayload {
                    reason: "image payload is missing",
                })?
                .to_vec();
            let encoding = match format {
                FORMAT_DIB => crate::ImageEncoding::Dib,
                FORMAT_DIB_V5 => crate::ImageEncoding::DibV5,
                _ => crate::ImageEncoding::Png,
            };
            Ok(ClipboardContent::Image {
                bytes,
                encoding,
                width,
                height,
            })
        }
        _ => Err(ClipboardError::MalformedPayload {
            reason: "envelope format tag is unknown",
        }),
    }
}

fn read_u32(bytes: &[u8], offset: &mut usize) -> Result<u32, ClipboardError> {
    let end = offset
        .checked_add(4)
        .ok_or(ClipboardError::MalformedPayload {
            reason: "file list length overflowed",
        })?;
    let slice = bytes
        .get(*offset..end)
        .ok_or(ClipboardError::MalformedPayload {
            reason: "file list header is truncated",
        })?;
    let mut raw = [0u8; 4];
    raw.copy_from_slice(slice);
    *offset = end;
    Ok(u32::from_le_bytes(raw))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::filter::{ExclusionMarkers, SnapshotContent};
    use crate::model::{ClipboardFormat, ItemSummary, SourceApp, SourceConfidence};

    fn legacy_item(id: u64, text: &str) -> ClipboardItem {
        ClipboardItem {
            id,
            format: ClipboardFormat::Text,
            bytes: text.len(),
            captured_at: id,
            copy_count: 1,
            first_copied_at: None,
            last_copied_at: None,
            copy_order: 0,
            sequence: id,
            source: None,
            confidence: SourceConfidence::Unknown,
            pinned: false,
            summary: ItemSummary::Text {
                characters: text.chars().count(),
            },
        }
    }

    fn write_legacy_store(
        dir: &Path,
        backend: &MemorySealBackend,
        items: &[(u64, &str)],
    ) -> Vec<u8> {
        let metadata = HistoryMetadata {
            version: METADATA_VERSION,
            store_id: None,
            next_id: items.iter().map(|(id, _)| *id).max().map_or(1, |id| id + 1),
            items: items
                .iter()
                .map(|(id, text)| legacy_item(*id, text))
                .collect(),
        };
        let bytes = serde_json::to_vec(&metadata).expect("encode legacy metadata");
        fs::write(dir.join("history.json"), &bytes).expect("write legacy history");
        for (id, text) in items {
            backend
                .seal(
                    &legacy_alias_for(*id),
                    &encode_payload(&ClipboardContent::text(*text)),
                )
                .expect("seal legacy payload");
        }
        bytes
    }

    fn open_store(dir: &Path, policy: CapturePolicy) -> (ClipboardStore, MemorySealBackend) {
        let backend = MemorySealBackend::new();
        let handle = backend.clone();
        let store =
            ClipboardStore::open_with_backend(dir, policy, Box::new(backend)).expect("store opens");
        (store, handle)
    }

    #[test]
    fn history_copy_moves_the_same_row_and_suppresses_its_native_replay() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        assert!(store.capture(text(1, "first"), 10).unwrap().is_stored());
        assert!(store.capture(text(2, "second"), 10).unwrap().is_stored());
        let id = store.items()[1].id;
        assert!(store.set_pinned(id, true).unwrap());
        assert_eq!(store.record_copy(id, 10).unwrap(), 1);
        assert_eq!(store.record_copy(id, 10).unwrap(), 1);
        assert_eq!(store.items()[0].id, id);
        assert!(store.items()[0].pinned);
        assert_eq!(store.items().len(), 2);

        store.expect_replayed_text("first");
        for _ in 0..2 {
            assert_eq!(
                store.capture_from(10, |_| Ok(text(3, "first"))).unwrap(),
                CaptureReport::Duplicate
            );
        }
        assert!(
            store
                .capture_from(10, |_| Ok(text(4, "other application")))
                .unwrap()
                .is_stored()
        );
        drop(store);

        let mut reopened = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .unwrap();
        assert_eq!(reopened.items()[1].id, id);
        assert_eq!(reopened.items()[1].copy_count, 1);
        assert_eq!(
            reopened.decrypt_item(id).unwrap().content,
            ClipboardContent::text("first")
        );
    }

    #[test]
    fn existing_history_metadata_defaults_to_one_copy() {
        let mut item = serde_json::to_value(legacy_item(7, "old item")).unwrap();
        let fields = item.as_object_mut().unwrap();
        fields.remove("copy_count");
        fields.remove("copy_order");
        fields.remove("first_copied_at");
        fields.remove("last_copied_at");
        let migrated: ClipboardItem = serde_json::from_value(item).unwrap();
        assert_eq!(migrated.copy_count, 1);
        assert_eq!(migrated.recency(), (7, 7));
    }

    #[test]
    fn identical_content_groups_only_within_the_same_source_app() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let editor = crate::SourceApp::windows_executable(r"C:\Editor\editor.exe").unwrap();
        let other = crate::SourceApp::windows_executable(r"C:\Other\editor.exe").unwrap();
        for (sequence, source) in [(1, &editor), (2, &other), (3, &editor)] {
            let copy = text(sequence, "same content")
                .with_source(source.clone(), SourceConfidence::Probable);
            assert!(store.capture(copy, sequence * 10).unwrap().is_stored());
        }
        assert_eq!(store.items().len(), 2);
        assert_eq!(store.items()[0].id, 1);
        assert_eq!(store.items()[0].copy_count, 2);
        assert_eq!(store.items()[0].first_copied_at, Some(10));
        assert_eq!(store.items()[0].last_copied_at, Some(30));
        assert_eq!(store.items()[1].copy_count, 1);
        assert_eq!(store.record_copy(1, 50).unwrap(), 2);
        drop(store);

        let store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .unwrap();
        assert_eq!(store.items()[0].last_copied_at, Some(30));
        assert!(
            store.items()[0]
                .source
                .as_ref()
                .unwrap()
                .same_application(&editor)
        );
        let metadata = fs::read_to_string(dir.path().join("history.json")).unwrap();
        assert!(!metadata.contains("C:\\\\Editor"));
    }

    #[test]
    fn ownerless_flush_reuses_the_attributed_image_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _backend) = open_store(dir.path(), CapturePolicy::default());
        let snipping = crate::SourceApp::new("Microsoft.ScreenSketch_8wekyb3d8bbwe").unwrap();
        let image = vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4];
        let attributed = ClipboardSnapshot::image_data(1, image.clone(), 320, 200)
            .with_source(snipping.clone(), SourceConfidence::Probable);
        assert!(store.capture(attributed, 10).unwrap().is_stored());
        let id = store.items()[0].id;

        // Snipping Tool flushes the same pixels to an ownerless object after
        // the first reader opens the offer.
        assert!(
            store
                .capture(ClipboardSnapshot::image_data(2, image, 320, 200), 11)
                .unwrap()
                .is_stored()
        );
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].id, id);
        assert_eq!(store.items()[0].copy_count, 1);
        assert_eq!(store.items()[0].last_copied_at, Some(10));
        assert_eq!(store.items()[0].sequence, 2);
        assert!(
            store.items()[0]
                .source
                .as_ref()
                .unwrap()
                .same_application(&snipping)
        );
    }

    #[test]
    fn late_attribution_upgrades_an_ownerless_image_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _backend) = open_store(dir.path(), CapturePolicy::default());
        let image = vec![0x89, b'P', b'N', b'G', 9, 8, 7];
        assert!(
            store
                .capture(
                    ClipboardSnapshot::image_data(1, image.clone(), 300, 200),
                    10
                )
                .unwrap()
                .is_stored()
        );
        let snipping = crate::SourceApp::new("SnippingTool").unwrap();
        assert!(
            store
                .capture(
                    ClipboardSnapshot::image_data(2, image, 300, 200)
                        .with_source(snipping.clone(), SourceConfidence::Probable),
                    11,
                )
                .unwrap()
                .is_stored()
        );
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].copy_count, 1);
        assert!(
            store.items()[0]
                .source
                .as_ref()
                .unwrap()
                .same_application(&snipping)
        );
    }

    #[test]
    fn screenshot_hint_folds_an_ownerless_flush_without_counting_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _backend) = open_store(dir.path(), CapturePolicy::default());
        let snipping = crate::SourceApp::new("Microsoft.ScreenSketch_8wekyb3d8bbwe").unwrap();
        let image = vec![0x89, b'P', b'N', b'G', 4, 5, 6];
        assert!(
            store
                .capture(
                    ClipboardSnapshot::image_data(1, image.clone(), 280, 180)
                        .with_source(snipping.clone(), SourceConfidence::Probable),
                    10,
                )
                .unwrap()
                .is_stored()
        );
        store.expect_source(snipping.clone(), 20);
        assert!(
            store
                .capture(ClipboardSnapshot::image_data(2, image, 280, 180), 11)
                .unwrap()
                .is_stored()
        );
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].copy_count, 1);
        assert_eq!(store.items()[0].last_copied_at, Some(10));
        assert!(
            store.items()[0]
                .source
                .as_ref()
                .unwrap()
                .same_application(&snipping)
        );
    }

    /// Test backend that reports no encoded budget at open and enables one
    /// later, modelling an embedding backend whose capability changes.
    #[derive(Clone)]
    struct LateBudgetBackend {
        inner: MemorySealBackend,
        enabled: Arc<std::sync::atomic::AtomicBool>,
    }

    impl LateBudgetBackend {
        fn new() -> Self {
            Self {
                inner: MemorySealBackend::new(),
                enabled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            }
        }
    }

    impl SealBackend for LateBudgetBackend {
        fn seal(&self, alias: &str, plaintext: &[u8]) -> Result<(), ClipboardError> {
            self.inner.seal(alias, plaintext)
        }

        fn open(&self, alias: &str) -> Result<Vec<u8>, ClipboardError> {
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

        fn encoded_memory_limit(&self) -> Option<usize> {
            self.enabled
                .load(std::sync::atomic::Ordering::SeqCst)
                .then_some(1024 * 1024)
        }

        fn encoded_memory_cost(&self, alias: &str, plaintext_len: usize) -> Option<usize> {
            self.encoded_memory_limit()
                .map(|_| alias.len() + plaintext_len + 64)
        }
    }

    #[test]
    fn persistent_store_rejects_a_budget_enabled_after_open() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = LateBudgetBackend::new();
        let handle = backend.clone();
        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect("store opens");
        assert!(store.is_persistent(), "no budget at open is persistent");
        assert!(matches!(
            store.capture(text(1, "first"), 1).expect("capture"),
            CaptureReport::Stored(_)
        ));
        let history = fs::read(dir.path().join(METADATA_FILE)).expect("history exists");
        let sealed_alias = store.alias_for(1);

        handle
            .enabled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let error = store
            .capture(text(2, "second"), 2)
            .expect_err("a late volatile budget must not enter the mixed path");
        assert!(matches!(error, ClipboardError::InvalidArgument { .. }));
        assert_eq!(store.items().len(), 1);
        assert_eq!(
            fs::read(dir.path().join(METADATA_FILE)).expect("history still exists"),
            history,
            "the rejected capture must not rewrite disk metadata"
        );
        assert_eq!(
            store.decrypt_item(1).expect("first row intact").content,
            ClipboardContent::text("first")
        );
        assert_eq!(
            handle.open(&sealed_alias).expect("sealed payload intact"),
            encode_payload(&ClipboardContent::text("first"))
        );
    }

    fn text(sequence: u64, value: &str) -> ClipboardSnapshot {
        ClipboardSnapshot::text(sequence, value)
    }

    #[test]
    fn native_capture_gate_does_not_invoke_a_provider() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let provider = |_: &CapturePolicy| panic!("a gated store invoked a clipboard reader");
        store.pause();
        assert_eq!(
            store.capture_from(1, provider).unwrap(),
            CaptureReport::Skipped(CaptureRejection::Paused)
        );
        store.resume();
        store.set_private_mode(true);
        assert_eq!(
            store.capture_from(2, provider).unwrap(),
            CaptureReport::Skipped(CaptureRejection::PrivateMode)
        );
        store.set_private_mode(false);
        store.lock();
        assert_eq!(
            store.capture_from(3, provider).unwrap(),
            CaptureReport::Skipped(CaptureRejection::Locked)
        );
        assert!(backend.is_empty());
        assert_eq!(store.cached_preview_count(), 0);
    }

    fn assert_no_sentinel(path: &Path, sentinel: &str) {
        let needle = sentinel.as_bytes();
        for entry in fs::read_dir(path).expect("read dir") {
            let entry = entry.expect("entry");
            let entry_path = entry.path();
            if entry_path.file_name().and_then(|name| name.to_str()) == Some(".lock") {
                // The cross-process lock file is held with no sharing; reading it
                // from the same process would fail and it contains no data.
                continue;
            }
            if entry.file_type().expect("file type").is_dir() {
                assert_no_sentinel(&entry_path, sentinel);
            } else {
                let bytes = fs::read(&entry_path).expect("read file");
                assert!(
                    !bytes.windows(needle.len()).any(|window| window == needle),
                    "plaintext sentinel reached {}",
                    entry_path.display()
                );
            }
        }
    }

    #[test]
    fn text_round_trip_is_sealed_and_metadata_has_no_content() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let sentinel = "unique clipboard sentinel 9f3ac2";
        let report = store.capture(text(1, sentinel), 100).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("expected stored");
        };
        assert_eq!(record.item.format, ClipboardFormat::Text);
        assert!(!record.item.pinned);

        assert!(backend.contains(&store.alias_for(record.item.id)));
        let metadata = fs::read_to_string(dir.path().join("history.json")).expect("metadata");
        assert!(!metadata.contains(sentinel));
        assert_no_sentinel(dir.path(), sentinel);

        let decrypted = store.decrypt_item(record.item.id).expect("decrypt");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, sentinel),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
    }

    #[test]
    fn file_list_round_trip_preserves_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        let paths = vec![
            "C:\\Users\\person\\one.txt".to_owned(),
            "C:\\Users\\person\\two.txt".to_owned(),
        ];
        let report = store
            .capture(ClipboardSnapshot::file_list(1, paths.clone()), 1)
            .expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("expected stored");
        };
        assert!(matches!(
            record.item.summary,
            crate::model::ItemSummary::FileList { files: 2 }
        ));
        let decrypted = store.decrypt_item(record.item.id).expect("decrypt");
        match &decrypted.content {
            ClipboardContent::FileList(actual) => assert_eq!(actual, &paths),
            ClipboardContent::Text(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
    }

    #[test]
    fn png_image_round_trip_preserves_dimensions_and_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let image = image::RgbaImage::from_pixel(3, 2, image::Rgba([20, 40, 60, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode png");
        let report = store
            .capture(ClipboardSnapshot::image_data(7, png.clone(), 3, 2), 1)
            .expect("capture image");
        let CaptureReport::Stored(record) = report else {
            panic!("expected stored image");
        };
        assert_eq!(record.item.format, crate::ClipboardFormat::Image);
        assert_eq!(
            record.item.summary,
            crate::ItemSummary::Image {
                width: 3,
                height: 2
            }
        );
        assert_eq!(
            store.preview(record.item.id, 32).expect("preview"),
            "Image (3×2)"
        );
        let decrypted = store.decrypt_item(record.item.id).expect("decrypt image");
        match &decrypted.content {
            ClipboardContent::Image {
                bytes: actual,
                encoding: crate::ImageEncoding::Png,
                width,
                height,
            } => {
                assert_eq!(actual, &png);
                assert_eq!((*width, *height), (3, 2));
            }
            _ => {
                panic!("wrong content")
            }
        }
        assert!(backend.contains(&store.alias_for(record.item.id)));
        assert!(
            !fs::read_to_string(dir.path().join("history.json"))
                .expect("metadata")
                .contains("Image (3×2)")
        );
    }

    #[test]
    fn sensitive_fixtures_never_reach_storage_or_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let fixtures = [
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
            "-----BEGIN PRIVATE KEY-----",
            "password=correct-horse-battery-staple",
            "4111 1111 1111 1111",
        ];
        for (index, fixture) in fixtures.iter().enumerate() {
            let report = store
                .capture(text(index as u64 + 1, fixture), index as u64 + 1)
                .expect("capture");
            assert_eq!(
                report,
                CaptureReport::Skipped(CaptureRejection::SensitiveContent)
            );
            assert!(!format!("{report:?}").contains(fixture));
            assert_no_sentinel(dir.path(), fixture);
        }
        assert!(store.items().is_empty());
        assert!(backend.is_empty());
        assert_eq!(store.cached_preview_count(), 0);
        assert!(matches!(
            store.preview(1, 20).expect_err("no item"),
            ClipboardError::ItemNotFound
        ));
    }

    #[test]
    fn truncated_oversized_and_credential_path_snapshots_never_seal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_item_bytes: 32,
            ..CapturePolicy::default()
        };
        let (mut store, backend) = open_store(dir.path(), policy);

        let truncated = ClipboardSnapshot::text(1, "truncated payload sentinel").truncated();
        assert_eq!(
            store.capture(truncated, 1).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::Truncated)
        );

        let oversized = ClipboardSnapshot::text(2, "x".repeat(33));
        assert_eq!(
            store.capture(oversized, 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::TooLarge {
                bytes: 33,
                limit: 32,
            })
        );

        let credentials =
            ClipboardSnapshot::file_list(3, vec!["/home/person/.ssh/id_rsa".to_owned()]);
        assert_eq!(
            store.capture(credentials, 3).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::SensitiveContent)
        );

        assert!(backend.is_empty());
        assert!(store.items().is_empty());
        assert_eq!(store.cached_preview_count(), 0);
        assert!(!dir.path().join("history.json").exists());
        assert_no_sentinel(dir.path(), "truncated payload sentinel");
        assert_no_sentinel(dir.path(), "id_rsa");
    }

    #[test]
    fn offered_mime_and_native_type_names_are_not_persisted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        let mut snapshot = ClipboardSnapshot::text(1, "ordinary payload sentinel")
            .with_mime_type("application/x-ansa-mime-sentinel");
        snapshot.offered_types = vec![
            "application/x-ansa-offered-type-sentinel".to_owned(),
            "public.utf8-plain-text".to_owned(),
        ];
        assert!(store.capture(snapshot, 1).expect("capture").is_stored());

        let metadata = fs::read_to_string(dir.path().join("history.json")).expect("metadata");
        for sentinel in [
            "application/x-ansa-mime-sentinel",
            "application/x-ansa-offered-type-sentinel",
            "public.utf8-plain-text",
            "ordinary payload sentinel",
        ] {
            assert!(!metadata.contains(sentinel), "{sentinel} reached metadata");
            assert_no_sentinel(dir.path(), sentinel);
        }
    }

    #[test]
    fn exclusion_markers_and_app_exclusions_prevent_sealing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            excluded_apps: vec!["keepass".into()],
            ..CapturePolicy::default()
        };
        let (mut store, backend) = open_store(dir.path(), policy);
        let marked =
            text(1, "hello").with_markers(ExclusionMarkers::new(Some(false), None, false, false));
        assert_eq!(
            store.capture(marked, 1).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::HistoryMarker)
        );

        let app = text(2, "hello").with_source(
            SourceApp::new("KeePass").expect("source"),
            SourceConfidence::Probable,
        );
        assert_eq!(
            store.capture(app, 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::AppExcluded)
        );
        assert!(backend.is_empty());
        assert!(store.items().is_empty());
    }

    #[test]
    fn quota_eviction_deletes_the_oldest_sealed_payload() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_items: 2,
            ..CapturePolicy::default()
        };
        let (mut store, backend) = open_store(dir.path(), policy);
        for sequence in 1..=3 {
            store
                .capture(text(sequence, "payload"), sequence)
                .expect("capture");
        }
        let ids = store.items().iter().map(|item| item.id).collect::<Vec<_>>();
        assert_eq!(ids, vec![3, 2]);
        assert_eq!(backend.len(), 2);
        assert!(!backend.contains(&store.alias_for(1)));
        assert!(backend.contains(&store.alias_for(2)));
        assert!(matches!(
            store.decrypt_item(1).expect_err("evicted"),
            ClipboardError::ItemNotFound
        ));
    }

    #[test]
    fn pinned_items_survive_eviction_and_can_be_deleted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_items: 2,
            ..CapturePolicy::default()
        };
        let (mut store, backend) = open_store(dir.path(), policy);
        let first = store.capture(text(1, "one"), 1).expect("capture");
        let CaptureReport::Stored(first) = first else {
            panic!("stored");
        };
        assert!(store.set_pinned(first.item.id, true).expect("pin"));
        store.capture(text(2, "two"), 2).expect("capture");
        store.capture(text(3, "three"), 3).expect("capture");

        assert!(store.item(first.item.id).is_some());
        assert_eq!(store.items().len(), 2);
        assert_eq!(backend.len(), 2);

        assert!(store.delete_item(first.item.id).expect("delete"));
        assert!(backend.contains(&store.alias_for(2)) || backend.contains(&store.alias_for(3)));
        assert!(!backend.contains(&store.alias_for(first.item.id)));
    }

    #[test]
    fn pinned_items_exhaust_the_quota_without_eviction() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_items: 1,
            ..CapturePolicy::default()
        };
        let (mut store, _) = open_store(dir.path(), policy);
        let first = store.capture(text(1, "one"), 1).expect("capture");
        let CaptureReport::Stored(first) = first else {
            panic!("stored");
        };
        store.set_pinned(first.item.id, true).expect("pin");
        assert_eq!(
            store.capture(text(2, "two"), 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::QuotaExhausted)
        );
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].id, first.item.id);
    }

    #[test]
    fn memory_only_capture_evicts_before_the_encoded_budget_stops_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("never-created");
        let vault = Vault::memory_only().expect("memory-only vault");
        assert!(
            !vault.status().mode.is_persistent(),
            "unexpected vault mode: {:?}",
            vault.status().mode
        );
        let mut store =
            ClipboardStore::open(&root, CapturePolicy::default(), vault).expect("store opens");
        assert!(
            !store.is_persistent(),
            "a volatile-budget backend must not use disk metadata"
        );

        // At the default text limit, 64 payloads use 8 MiB of plaintext. The
        // hex-encoded volatile vault envelope needs more than 16 MiB, so capture
        // must evict an unpinned row before sealing.
        let fill = "x".repeat(crate::model::DEFAULT_MAX_ITEM_BYTES);
        let first = store.capture(text(1, &fill), 1).expect("capture");
        let CaptureReport::Stored(first) = first else {
            panic!("expected stored");
        };
        assert!(store.set_pinned(first.item.id, true).expect("pin"));

        for sequence in 2..=70 {
            let report = store
                .capture(text(sequence, &fill), sequence)
                .unwrap_or_else(|error| {
                    panic!(
                        "capture {sequence} failed: {error:?}; items={}",
                        store.items().len()
                    )
                });
            let CaptureReport::Stored(record) = report else {
                panic!("capture {sequence} was not stored: {report}");
            };
            assert!(
                record.evicted.is_empty() || sequence >= 64,
                "unexpected early eviction at {sequence}"
            );
            if sequence == 64 {
                assert_eq!(
                    store.items().len(),
                    63,
                    "the encoded memory budget, not the plaintext history quota, must evict"
                );
            }
        }

        assert!(store.item(first.item.id).is_some(), "pinned row survived");
        assert_eq!(store.items().len(), 63);
        assert!(!store.items().iter().any(|item| item.id == 2));
        let pinned = store
            .decrypt_item(first.item.id)
            .expect("pinned payload remains sealed");
        match &pinned.content {
            ClipboardContent::Text(value) => assert_eq!(value, &fill),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
        let newest = store.items()[0].id;
        assert_eq!(
            store
                .decrypt_item(newest)
                .expect("newest payload remains sealed")
                .content
                .byte_len(),
            fill.len()
        );
        assert!(!root.exists(), "memory-only capture must not touch disk");

        // With every remaining row pinned, the only eviction candidate is the
        // new item itself. The encoded budget must reject it rather than evict
        // a pinned row.
        let pinned: Vec<u64> = store.items().iter().map(|item| item.id).collect();
        for id in &pinned {
            assert!(store.set_pinned(*id, true).expect("pin remaining row"));
        }
        assert_eq!(
            store
                .capture(text(71, &fill), 71)
                .expect("capture is rejected"),
            CaptureReport::Skipped(CaptureRejection::QuotaExhausted)
        );
        assert_eq!(store.items().len(), pinned.len());
        assert!(pinned.iter().all(|id| store.item(*id).is_some()));
        assert!(!root.exists());
    }

    #[test]
    fn volatile_budget_backend_open_is_non_persistent_and_writes_no_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("never-created");
        let vault = Vault::memory_only().expect("memory-only vault");
        let policy = CapturePolicy {
            max_items: 1,
            ..CapturePolicy::default()
        };
        let mut store =
            ClipboardStore::open_with_backend(&root, policy, Box::new(VaultBackend::new(vault)))
                .expect("volatile store opens");

        assert!(
            !store.is_persistent(),
            "an encoded-budget backend must construct a non-persistent store"
        );
        assert!(!root.exists(), "the store directory must not be created");

        // Two valid rows exercise the reduced-history pre-commit and
        // transactional replacement path. With no persisted metadata there is
        // no final history write that can fail after the victim is removed.
        for (sequence, value) in [(1, "first volatile row"), (2, "second volatile row")] {
            let report = store
                .capture(text(sequence, value), sequence)
                .expect("capture");
            assert!(
                matches!(report, CaptureReport::Stored(_)),
                "capture {sequence} was not stored: {report}"
            );
        }
        assert_eq!(store.items().len(), 1);
        assert_eq!(store.items()[0].sequence, 2);
        assert!(store.persist_history(&store.history.clone()).is_ok());
        assert!(store.persist_manifest().is_ok());
        for name in [".lock", "history.json", "manifest.json"] {
            assert!(
                !root.join(name).exists(),
                "{name} must not exist for a volatile-budget backend"
            );
        }
        assert!(!root.exists());
    }

    #[test]
    fn duplicate_sequence_is_not_stored_twice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        store.capture(text(7, "one"), 1).expect("capture");
        assert_eq!(
            store.capture(text(7, "one"), 2).expect("capture"),
            CaptureReport::Duplicate
        );
        assert_eq!(store.items().len(), 1);
    }

    #[test]
    fn pause_and_private_mode_stop_capture_immediately() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        store.pause();
        assert!(store.state().paused);
        assert_eq!(
            store.capture(text(1, "hello"), 1).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::Paused)
        );
        store.resume();
        store.set_private_mode(true);
        assert!(store.state().private_mode);
        assert_eq!(
            store.capture(text(2, "hello"), 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::PrivateMode)
        );
        assert!(backend.is_empty());
        assert!(store.items().is_empty());
    }

    #[test]
    fn lock_blocks_capture_and_wipes_previews_then_unlock_rebuilds_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        let report = store.capture(text(1, "preview me"), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        assert_eq!(
            store.preview(record.item.id, 20).expect("preview"),
            "preview me"
        );
        assert_eq!(store.cached_preview_count(), 1);

        store.lock();
        assert!(store.state().locked);
        assert_eq!(store.cached_preview_count(), 0);
        assert_eq!(
            store.capture(text(2, "blocked"), 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::Locked)
        );
        assert!(matches!(
            store.preview(record.item.id, 20).expect_err("locked"),
            ClipboardError::Locked
        ));

        store.unlock().expect("unlock");
        assert_eq!(store.items().len(), 1);
        assert_eq!(
            store.preview(record.item.id, 20).expect("preview"),
            "preview me"
        );
        store.capture(text(3, "after"), 3).expect("capture");
        assert_eq!(store.items().len(), 2);
    }

    #[test]
    fn an_external_backend_lock_is_observed_and_clears_previews() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let report = store.capture(text(1, "preview"), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        store.preview(record.item.id, 20).expect("preview");
        assert_eq!(store.cached_preview_count(), 1);

        backend.lock();
        assert_eq!(
            store.capture(text(2, "blocked"), 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::Locked)
        );
        assert_eq!(store.cached_preview_count(), 0);
        assert!(matches!(
            store.decrypt_item(record.item.id).expect_err("locked"),
            ClipboardError::Locked
        ));
    }

    #[test]
    fn per_item_delete_and_clear_all_remove_payloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        let first = store.capture(text(1, "one"), 1).expect("capture");
        let CaptureReport::Stored(first) = first else {
            panic!("stored");
        };
        let second = store.capture(text(2, "two"), 2).expect("capture");
        let CaptureReport::Stored(second) = second else {
            panic!("stored");
        };

        assert!(store.delete_item(first.item.id).expect("delete"));
        assert!(!backend.contains(&store.alias_for(first.item.id)));
        assert!(backend.contains(&store.alias_for(second.item.id)));
        assert_eq!(store.items().len(), 1);

        assert_eq!(store.clear_all().expect("clear"), 1);
        assert!(store.items().is_empty());
        assert!(backend.is_empty());
    }

    #[test]
    fn metadata_survives_reopen_and_enforces_a_shrunk_policy() {
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
            for sequence in 1..=3 {
                store
                    .capture(text(sequence, "payload"), sequence)
                    .expect("capture");
            }
        }
        let policy = CapturePolicy {
            max_items: 1,
            ..CapturePolicy::default()
        };
        let (store, _) = open_store(dir.path(), policy);
        assert_eq!(store.items().len(), 1);
        assert_no_sentinel(dir.path(), "payload");
    }

    #[test]
    fn age_quota_is_enforced_on_capture() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_age_secs: 10,
            ..CapturePolicy::default()
        };
        let (mut store, backend) = open_store(dir.path(), policy);
        store.capture(text(1, "old"), 0).expect("capture");
        store.capture(text(2, "new"), 100).expect("capture");
        assert_eq!(store.items().len(), 1);
        assert!(!backend.contains(&store.alias_for(1)));
        assert!(backend.contains(&store.alias_for(2)));
    }

    #[test]
    fn policy_update_evicts_and_deletes_old_payloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        store.capture(text(1, "one"), 1).expect("capture");
        store.capture(text(2, "two"), 2).expect("capture");
        let evicted = store
            .update_policy(CapturePolicy {
                max_items: 1,
                ..CapturePolicy::default()
            })
            .expect("policy");
        assert_eq!(evicted, vec![1]);
        assert_eq!(store.items().len(), 1);
        assert!(!backend.contains(&store.alias_for(1)));
    }

    #[test]
    fn corrupt_metadata_is_rejected_without_echoing_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("history.json"), b"{ not json }").expect("write");
        let backend = MemorySealBackend::new();
        let error = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect_err("corrupt");
        assert!(matches!(error, ClipboardError::CorruptHistory { .. }));
        assert!(!error.to_string().contains("not json"));
    }

    #[test]
    fn malformed_envelopes_are_rejected() {
        assert!(decode_payload(b"nope").is_err());
        assert!(decode_payload(b"ACB1\x01\x09").is_err());
        let mut text = encode_payload(&ClipboardContent::text("hello"));
        text.push(b'x');
        // Text envelopes consume the rest, so trailing bytes are content, not
        // an error; the file-list path proves strict framing.
        assert!(decode_payload(&text).is_ok());
        let mut files = encode_payload(&ClipboardContent::file_list(vec!["a".into()]));
        files.push(b'x');
        assert!(decode_payload(&files).is_err());
    }

    #[test]
    fn preview_cache_is_bounded_and_removed_with_items() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        let report = store.capture(text(1, "preview"), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        store.preview(record.item.id, 20).expect("preview");
        assert_eq!(store.cached_preview_count(), 1);
        store.delete_item(record.item.id).expect("delete");
        assert_eq!(store.cached_preview_count(), 0);
    }

    #[test]
    fn image_snapshot_is_reported_unsupported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        assert_eq!(
            store
                .capture(
                    ClipboardSnapshot::image(1, "image capture is not implemented"),
                    1
                )
                .expect("capture"),
            CaptureReport::Skipped(CaptureRejection::ImageUnsupported)
        );
        assert!(backend.is_empty());
    }

    #[test]
    fn snapshot_debug_does_not_echo_text() {
        let snapshot = ClipboardSnapshot {
            sequence: 1,
            content: SnapshotContent::Text("secret sentinel".into()),
            markers: ExclusionMarkers::default(),
            source: None,
            confidence: SourceConfidence::Unknown,
            mime_type: Some("text/plain".into()),
            offered_types: vec!["secondary-secret-sentinel".into()],
            truncated: false,
        };
        assert!(!format!("{snapshot:?}").contains("secret sentinel"));
        assert!(!format!("{snapshot:?}").contains("secondary-secret-sentinel"));
    }

    #[test]
    fn eviction_removes_the_cached_preview() {
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = CapturePolicy {
            max_items: 1,
            ..CapturePolicy::default()
        };
        let (mut store, _) = open_store(dir.path(), policy);
        let first = store.capture(text(1, "first preview"), 1).expect("capture");
        let CaptureReport::Stored(first) = first else {
            panic!("stored");
        };
        store.preview(first.item.id, 30).expect("preview");
        assert_eq!(store.cached_preview_count(), 1);

        store
            .capture(text(2, "second preview"), 2)
            .expect("capture");
        assert_eq!(store.cached_preview_count(), 0);
    }

    #[test]
    fn manifest_cleanup_removes_only_recorded_unreferenced_aliases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, backend) = open_store(dir.path(), CapturePolicy::default());
        store.capture(text(1, "live"), 1).expect("capture");
        let live_alias = store.alias_for(1);
        let orphan_alias = store.alias_for(999);
        store.manifest.aliases.insert(orphan_alias.clone());
        store.manifest.present = true;
        store.persist_manifest().expect("manifest");
        backend
            .seal(&orphan_alias, b"orphaned envelope")
            .expect("seed orphan");
        backend
            .seal("ansa-clip-vault-note", b"keep me")
            .expect("seed prefixed unrelated");

        store.reload_index().expect("reload");
        assert!(!backend.contains(&orphan_alias));
        assert!(backend.contains(&live_alias));
        assert!(backend.contains("ansa-clip-vault-note"));
    }

    #[test]
    fn missing_history_never_wipes_manifest_seals_and_advances_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("store");
        let report = store
            .capture(text(1, "survives reset"), 1)
            .expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        let old_alias = store.alias_for(record.item.id);
        drop(store);
        fs::remove_file(dir.path().join("history.json")).expect("remove history");

        let mut reopened = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("reopen");
        assert!(reopened.items().is_empty());
        assert!(
            backend.contains(&old_alias),
            "missing history deleted a seal"
        );

        let report = reopened.capture(text(2, "new item"), 2).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        assert_eq!(record.item.id, 2);
        assert!(backend.contains(&old_alias));
        assert!(backend.contains(&reopened.alias_for(record.item.id)));
    }

    #[test]
    fn empty_history_never_wipes_manifest_seals() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("store");
        let report = store.capture(text(1, "kept"), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        let alias = store.alias_for(record.item.id);
        let store_id = store.store_id.clone();
        drop(store);

        let empty = HistoryMetadata {
            version: METADATA_VERSION,
            store_id: Some(store_id),
            next_id: 2,
            items: Vec::new(),
        };
        fs::write(
            dir.path().join("history.json"),
            serde_json::to_vec(&empty).expect("encode"),
        )
        .expect("write empty history");

        let reopened = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("reopen");
        assert!(reopened.items().is_empty());
        assert!(
            backend.contains(&alias),
            "empty history deleted a manifest seal"
        );
    }

    #[test]
    fn legacy_store_is_migrated_and_legacy_aliases_are_cleaned() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let legacy_bytes = write_legacy_store(
            dir.path(),
            &backend,
            &[(1, "legacy one"), (2, "legacy two")],
        );

        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("legacy migration");
        assert_eq!(store.items().len(), 2);

        let new_one = store.alias_for(1);
        let new_two = store.alias_for(2);
        assert!(backend.contains(&new_one));
        assert!(backend.contains(&new_two));
        assert!(!backend.contains(&legacy_alias_for(1)));
        assert!(!backend.contains(&legacy_alias_for(2)));

        let decrypted = store.decrypt_item(1).expect("decrypt migrated item");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, "legacy one"),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
        assert_ne!(
            fs::read(dir.path().join("history.json")).expect("history"),
            legacy_bytes
        );

        let upgraded: HistoryMetadata =
            serde_json::from_slice(&fs::read(dir.path().join("history.json")).expect("history"))
                .expect("decode upgraded history");
        assert!(upgraded.store_id.as_deref().is_some_and(is_valid_store_id));

        let manifest: ManifestFile =
            serde_json::from_slice(&fs::read(dir.path().join("manifest.json")).expect("manifest"))
                .expect("decode manifest");
        assert_eq!(manifest.store_id, upgraded.store_id.expect("store id"));
        assert!(manifest.aliases.contains(&new_one));

        backend
            .seal(&legacy_alias_for(1), b"leftover legacy one")
            .expect("seed leftover");
        assert!(store.delete_item(1).expect("delete"));
        assert!(!backend.contains(&new_one));
        assert!(!backend.contains(&legacy_alias_for(1)));

        backend
            .seal(&legacy_alias_for(2), b"leftover legacy two")
            .expect("seed leftover");
        assert_eq!(store.clear_all().expect("clear"), 1);
        assert!(!backend.contains(&new_two));
        assert!(!backend.contains(&legacy_alias_for(2)));
    }

    #[test]
    fn corrupt_legacy_store_refuses_without_modifying_the_old_store() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let metadata = HistoryMetadata {
            version: METADATA_VERSION,
            store_id: None,
            next_id: 3,
            items: vec![
                legacy_item(1, "readable legacy"),
                legacy_item(2, "unreadable legacy"),
            ],
        };
        let bytes = serde_json::to_vec(&metadata).expect("encode");
        fs::write(dir.path().join("history.json"), &bytes).expect("history");
        backend
            .seal(
                &legacy_alias_for(1),
                &encode_payload(&ClipboardContent::text("readable legacy")),
            )
            .expect("seal readable legacy");

        let error = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect_err("corrupt legacy store must not open");
        assert!(matches!(error, ClipboardError::LegacyLayout { .. }));
        assert_eq!(
            fs::read(dir.path().join("history.json")).expect("history"),
            bytes
        );
        assert!(!dir.path().join("manifest.json").exists());
        assert_eq!(backend.aliases(), vec![legacy_alias_for(1)]);
        assert!(!backend.contains(&legacy_alias_for(2)));

        backend
            .seal(
                &legacy_alias_for(2),
                &encode_payload(&ClipboardContent::text("unreadable legacy")),
            )
            .expect("repair legacy payload");
        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect("migration succeeds after repair");
        let decrypted = store.decrypt_item(1).expect("decrypt readable");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, "readable legacy"),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
        let decrypted = store.decrypt_item(2).expect("decrypt repaired");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, "unreadable legacy"),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
    }

    #[test]
    fn legacy_store_with_an_unexpected_manifest_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        write_legacy_store(dir.path(), &backend, &[(1, "legacy")]);
        let manifest = ManifestFile {
            version: MANIFEST_VERSION,
            store_id: generate_store_id(),
            aliases: Vec::new(),
        };
        fs::write(
            dir.path().join("manifest.json"),
            serde_json::to_vec(&manifest).expect("encode"),
        )
        .expect("manifest");

        let error = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect_err("ambiguous legacy state must be refused");
        assert!(matches!(error, ClipboardError::LegacyLayout { .. }));
        assert!(dir.path().join("history.json").exists());
    }

    #[cfg(windows)]
    #[test]
    fn vault_legacy_store_migrates_with_real_dpapi() {
        let dir = tempfile::tempdir().expect("tempdir");
        let vault_path = dir.path().join("vault");
        let store_path = dir.path().join("store");
        fs::create_dir_all(&store_path).expect("store dir");

        let vault = Vault::open(&vault_path).expect("vault");
        vault
            .put_secret(
                &legacy_alias_for(1),
                &encode_payload(&ClipboardContent::text("legacy dpapi text")),
            )
            .expect("legacy secret");
        let metadata = HistoryMetadata {
            version: METADATA_VERSION,
            store_id: None,
            next_id: 2,
            items: vec![legacy_item(1, "legacy dpapi text")],
        };
        fs::write(
            store_path.join("history.json"),
            serde_json::to_vec(&metadata).expect("encode"),
        )
        .expect("history");

        let mut store = ClipboardStore::open(&store_path, CapturePolicy::default(), vault)
            .expect("legacy migration");
        let new_alias = store.alias_for(1);
        let decrypted = store.decrypt_item(1).expect("decrypt migrated secret");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, "legacy dpapi text"),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }

        let verifier = Vault::open(&vault_path).expect("second vault handle");
        let aliases = verifier.list_secrets().expect("list");
        assert!(aliases.contains(&new_alias));
        assert!(!aliases.contains(&legacy_alias_for(1)));
    }

    #[test]
    fn store_identity_survives_reopen_and_decrypts_existing_items() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let mut store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("store");
        let report = store.capture(text(1, "identity"), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        drop(store);

        let mut reopened = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend),
        )
        .expect("reopen");
        let decrypted = reopened.decrypt_item(record.item.id).expect("decrypt");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, "identity"),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }
    }

    #[test]
    fn a_second_open_is_already_locked_and_drop_releases_the_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backend = MemorySealBackend::new();
        let store = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect("first store");
        let error = ClipboardStore::open_with_backend(
            dir.path(),
            CapturePolicy::default(),
            Box::new(backend.clone()),
        )
        .expect_err("second open must fail");
        assert!(matches!(error, ClipboardError::AlreadyLocked));
        drop(store);
        ClipboardStore::open_with_backend(dir.path(), CapturePolicy::default(), Box::new(backend))
            .expect("lock released on drop");
    }

    #[test]
    fn errors_and_reports_never_echo_sensitive_fixtures() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut store, _) = open_store(dir.path(), CapturePolicy::default());
        let sentinel = "password=unique-message-sentinel";
        let report = store.capture(text(1, sentinel), 1).expect("capture");
        let rendered = format!("{report} {report:?}");
        assert!(!rendered.contains("unique-message-sentinel"));
        assert_eq!(
            report,
            CaptureReport::Skipped(CaptureRejection::SensitiveContent)
        );

        let error = store.decrypt_item(404).expect_err("missing");
        let rendered = format!("{error} {error:?}");
        assert!(!rendered.to_ascii_lowercase().contains("sentinel"));
    }

    #[cfg(windows)]
    #[test]
    fn vault_backend_round_trip_never_writes_plaintext() {
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = Vault::open(dir.path().join("vault")).expect("vault");
        let mut store =
            ClipboardStore::open(dir.path().join("store"), CapturePolicy::default(), vault)
                .expect("store");
        let sentinel = "vault sentinel 5c1d9e";
        let report = store.capture(text(1, sentinel), 1).expect("capture");
        let CaptureReport::Stored(record) = report else {
            panic!("stored");
        };
        assert_no_sentinel(dir.path(), sentinel);
        let decrypted = store.decrypt_item(record.item.id).expect("decrypt");
        match &decrypted.content {
            ClipboardContent::Text(value) => assert_eq!(value, sentinel),
            ClipboardContent::FileList(_) | ClipboardContent::Image { .. } => {
                panic!("wrong content")
            }
        }

        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        assert_eq!(
            store.capture(text(2, secret), 2).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::SensitiveContent)
        );
        assert_eq!(store.items().len(), 1);

        let marked = text(3, "marked fixture").with_markers(ExclusionMarkers::new(
            Some(false),
            None,
            false,
            false,
        ));
        assert_eq!(
            store.capture(marked, 3).expect("capture"),
            CaptureReport::Skipped(CaptureRejection::HistoryMarker)
        );
        assert_eq!(store.items().len(), 1);

        let verifier = Vault::open(dir.path().join("vault")).expect("second vault handle");
        assert_eq!(verifier.list_secrets().expect("list").len(), 1);
        assert_no_sentinel(dir.path(), secret);
        assert_no_sentinel(dir.path(), "marked fixture");
    }
}
