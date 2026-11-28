# Phase 2 local features — parallel work contract

Status: the four tickets landed on their branches and were integrated into
`phase-2/integration`; see [phase-2-local-features.md](phase-2-local-features.md)
for results and evidence. This document remains the seam/ownership record that
let A3, A4, A5 and A6 land independently.

The Phase 1 slice is [phase-1-core-launcher.md](phase-1-core-launcher.md). Phase
0 ownership and frozen interfaces remain in
[phase-0-scaffold.md](phase-0-scaffold.md).

## Tickets and file ownership

| Ticket | Branch | Owns | Must not edit |
|---|---|---|---|
| A3 Clipboard history | `feat/a3-clipboard` | `crates/clipboard/**`, `crates/platform-api/src/insertion.rs` (+ `insertion/**`), `crates/platform-windows/src/insertion.rs`, `crates/ui-gpui/src/views/clipboard.rs` | workspace `Cargo.toml`, `crates/alpha/**`, `ui-gpui/src/{lib,shell,input,navigation,dispatch}.rs`, other views |
| A4 Snippets | `feat/a4-snippets` | `crates/snippets/**`, `crates/ui-gpui/src/views/snippets.rs` | workspace `Cargo.toml`, `crates/clipboard/**`, `crates/alpha/**`, shell modules, other views |
| A5 Scripts | `feat/a5-scripts` | `crates/scripts/**`, `crates/ui-gpui/src/views/scripts.rs` | workspace `Cargo.toml`, `crates/alpha/**`, shell modules, other views |
| A6 Window management | `feat/a6-windows` | `crates/platform-api/src/window.rs` (+ `window/**`), `crates/platform-windows/src/window.rs`, `crates/ui-gpui/src/views/windows.rs` | workspace `Cargo.toml`, `crates/alpha/**`, shell modules, other views |

A0 owns composition (`crates/alpha/**`), the shell (`ui-gpui/src/shell.rs`,
`input.rs`, `navigation.rs`, `dispatch.rs`, `lib.rs`), `views/mod.rs`, workspace
wiring and the Phase 2 acceptance record.

## Dependency rules

- Feature crates may depend on `ansa-domain`, `ansa-search`, `ansa-clipboard`
  (A4 only) and `serde`/`serde_json`. They must **not** depend on `ansa-alpha`:
  the provider/handler traits are frozen in `ansa-alpha`, so a feature -> alpha
  edge would create a cycle when alpha composes the feature.
- `ansa-alpha` already depends on `ansa-clipboard`, `ansa-snippets` and
  `ansa-scripts`. `ansa-ui-gpui` depends only on `ansa-alpha`, `ansa-platform-api`
  and existing crates.
- Do not add new external crates. The build runs `cargo ... --offline`. Reuse the
  pinned workspace dependencies (`windows = 0.61.3`, `x11rb`, `objc2*`,
  `rustix`, `serde`, `serde_json`, `tempfile`). If a new dependency seems
  necessary, stop and report instead of editing network resolution.
- Adding a feature to an existing pinned dependency in your own crate manifest
  is allowed. Do not change the workspace root manifest.

## Integration surface

A0 will write thin adapters in `ansa-alpha` and one shared list mode in the
shell. To keep that mechanical, each branch should expose the following public
surface (extra items are fine; do not remove or rename these without reporting).

### A3 — clipboard history

`ansa-clipboard` (new module, re-exported at the crate root):

```rust
pub struct ClipboardService { /* owns ClipboardStore + capture state */ }
impl ClipboardService {
    pub fn open(root: impl AsRef<Path>, policy: CapturePolicy, vault: Vault)
        -> Result<Self, ClipboardError>;
    pub fn poll(&mut self, now: u64) -> Result<CaptureReport, ClipboardError>;
    pub fn state(&self) -> StoreState;
    pub fn items(&self) -> &[ClipboardItem];
    pub fn search(&mut self, query: &str, limit: usize)
        -> Result<Vec<ClipboardMatch>, ClipboardError>;
    pub fn preview(&mut self, id: u64) -> Result<String, ClipboardError>;
    pub fn copy_or_insert(
        &mut self,
        id: u64,
        target: &mut dyn PasteTarget, // or host+target, A3 chooses
        policy: InsertionPolicy,
        config: InsertionConfig,
    ) -> Result<InsertionOutcome, ClipboardError>;
    pub fn pin(&mut self, id: u64, pinned: bool) -> Result<bool, ClipboardError>;
    pub fn delete(&mut self, id: u64) -> Result<bool, ClipboardError>;
    pub fn clear(&mut self) -> Result<usize, ClipboardError>;
    pub fn set_paused(&mut self, paused: bool);
    pub fn set_private_mode(&mut self, enabled: bool);
}

pub struct ClipboardMatch {
    pub item: ClipboardItem,
    pub preview: String,
    pub score: u32,
}
```

`platform-api::insertion` must provide a native host factory:

```rust
pub fn system_insertion_host() -> Box<dyn InsertionHost>;
```

On Windows this returns a working clipboard-write + target-observation + paste
host. On macOS/Linux it may return an explicit unsupported host; do not claim
`Inserted` without destination evidence. The checked transaction stays in
`ansa-clipboard`; the platform host only performs native operations.

Required tests: capture → search → copy-only fallback; pin/delete/quota;
privacy gate blocks capture; search is bounded and does not block on I/O;
`execute_insertion` path through the new host fake. A real clipboard/system
probe may be `#[ignore]` and documented.

### A4 — snippets

`ansa-snippets`:

```rust
pub struct Snippet { /* id, name, keyword, body, tags, timestamps */ }
pub struct SnippetLibrary { /* CRUD, validation, search, JSON import/export */ }
pub struct PlaceholderContext { /* date/time, clipboard text, uuid source */ }
pub fn expand_placeholders(body: &str, context: &PlaceholderContext)
    -> Result<String, SnippetError>;
pub fn paste_snippet(
    paste: &mut dyn PasteTarget,
    snippet: &Snippet,
    context: &PlaceholderContext,
    policy: InsertionPolicy,
    config: InsertionConfig,
) -> Result<InsertionOutcome, SnippetError>;
```

- Placeholder set is explicit and documented. Suggested minimum:
  `{date}`, `{time}`, `{datetime}`, `{clipboard}`, `{uuid}`. Unknown
  placeholders are an error, never silently emitted.
- Limits: bounded name/body/tag counts and bytes; reject empty body.
- Storage payload is versioned JSON so A0 can persist each snippet as a
  `feature.snippet` record. Provide `to_payload_json` / `from_payload_json`.
- Insertion must use `ansa_clipboard::PasteTarget`; no private paste path.
- CRUD/storage/expansion can be finished before the shared insert path; the
  trait already exists at this commit.

Required tests: create/update/delete/list; payload round-trip and rejection;
each placeholder and unknown placeholder; copy-only insertion through a
`PasteTarget` fake; automatic insertion going through the same fake.

### A5 — scripts

`ansa-scripts`:

```rust
pub struct Script { /* id, name, keyword, program, args, cwd, env, description */ }
pub struct ScriptLibrary { /* CRUD, validation, search, versioned payload */ }
pub struct ScriptRunner { /* start, events, cancel */ }
pub enum ScriptEvent { Started, Stdout(String), Stderr(String), Exited { code: Option<i32> }, Killed, Error(String) }
impl ScriptRunner {
    pub fn start(&mut self, script: &Script) -> Result<RunId, ScriptError>;
    pub fn try_recv(&mut self) -> Option<ScriptEvent>;
    pub fn cancel(&mut self, run: RunId) -> Result<bool, ScriptError>;
    pub fn running(&self, run: RunId) -> bool;
}
```

- Output is streamed line-wise through a **bounded** channel; slow consumers
  must not grow memory without bound. Include an explicit truncation event or
  documented drop policy.
- Cancellation kills the entire process tree. Windows: Job Object (or an
  equally reviewed mechanism) rather than only `Child::kill`. Unix: process
  group/session kill.
- No shell interpolation of user arguments; execute the program and argument
  vector directly. Reject empty program.
- Do not inherit unbounded environment; document which variables are passed.

Required tests: library CRUD/validation; payload round-trip; stdout/stderr
ordering or bounded delivery; a real short-lived process; cancellation kills a
child process (platform-gated, deterministic).

### A6 — window management

`ansa-platform-api::window`:

```rust
pub struct WindowInfo { /* opaque id, title, app, pid, bounds, focused, display */ }
pub enum WindowAction { Focus, Minimize, Maximize, Restore, Center, LeftHalf, RightHalf, TopHalf, BottomHalf, NextDisplay, PreviousDisplay }
pub enum WindowCapability { Available, Unsupported { reason: &'static str } }
pub struct WindowCapabilities { /* enumerate, focus, move_resize, displays */ }
pub enum WindowOutcome { Applied, Unverified { reason: String }, Unsupported { reason: String }, Denied { reason: String } }
pub fn window_capabilities() -> WindowCapabilities;
pub fn list_windows() -> Result<Vec<WindowInfo>, WindowError>;
pub fn perform_window_action(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError>;
```

- Windows: enumerate top-level windows, focus/restore, snap/move within the
  monitor work area, move across monitors.
- macOS: focus via `NSRunningApplication`; move/snap only when an available,
  reviewed path is observed (Accessibility/AppleScript). Report
  `Denied`/`Unsupported` when permission is missing. Never claim `Applied`
  without a post-action observation where the platform permits one.
- X11: EWMH client list, `_NET_ACTIVE_WINDOW`, `_NET_WM_STATE`,
  `_NET_MOVERESIZE_WINDOW`/`ConfigureWindow`. A request is `Unverified` unless a
  post-action read confirms it.
- Wayland: `Unsupported { reason: "..." }` for enumeration and actions; do not
  attempt X11 calls under Wayland.
- The launcher's own window must be excluded or clearly marked.

Required tests: pure geometry/work-area snapping math; action parsing;
Wayland reports unsupported without calling X11; cfg-gated platform smoke tests
may be ignored when no display is available.

### Views

Each `ui-gpui/src/views/<feature>.rs` should stay a thin, GPUI-free model plus
the existing `VIEW` constant. Suggested shape (A0 will render it):

```rust
pub(crate) struct ClipboardMode { /* rows, query, selected, status */ }
impl ClipboardMode {
    pub(crate) fn open(/* &mut DailyDriver or service */) -> Self;
    pub(crate) fn apply_query(&mut self, query: &str);
    pub(crate) fn rows(&self) -> &[FeatureRow];
    pub(crate) fn select(&mut self, delta: i32);
    pub(crate) fn activate(&mut self) -> Option<ClipboardAction>;
}
```

`FeatureRow` may be added in the view file; A0 will merge it into `views/mod.rs`.
If the view is not yet reachable from the shell, put `#![allow(dead_code)]` at
the top of the view file with a comment naming A0 integration; A0 removes it.
Do not edit `views/mod.rs` in a ticket branch.

## Acceptance commands per branch

```powershell
cargo fmt -p <your-crate> -p ansa-ui-gpui
cargo test -p <your-crate> --locked --offline
cargo clippy -p <your-crate> -p ansa-ui-gpui --all-targets --locked --offline -- -D warnings
```

A3 additionally checks `cargo test -p ansa-clipboard --locked --offline` and
`cargo check -p ansa-platform-api --locked --offline`. A6 checks
`cargo test -p ansa-platform-api --locked --offline` and
`cargo check -p ansa-platform-windows --locked --offline`.

Commit with a conventional message (`feat(clipboard): ...`,
`feat(snippets): ...`, `feat(scripts): ...`, `feat(windows): ...`) and leave the
worktree clean. State explicitly in the final report what is implemented,
what is only cfg-checked, and which tests ran.

## Merge order

1. A3 insertion service/host.
2. A4 snippets (uses the published `PasteTarget`).
3. A5 scripts (independent).
4. A6 windows (independent).
5. A0 integration: providers/handlers, shell modes, alpha persistence, docs and
   workspace validation.
