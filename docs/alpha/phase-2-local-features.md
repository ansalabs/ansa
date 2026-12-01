# Phase 2 local features

Status: implemented and locally validated 2026-11-28. This records the four
independent local-feature workstreams, their merge order and the evidence for
each exit criterion. It is not a claim that the human, cross-platform or
real-insertion acceptance gates are closed.

The parallel seam and file ownership are in
[phase-2-contracts.md](phase-2-contracts.md). Phase 0 interfaces remain in
[phase-0-scaffold.md](phase-0-scaffold.md); Phase 1 is
[phase-1-core-launcher.md](phase-1-core-launcher.md).

## Workstreams

| Ticket | Agent | Branch (commit) | Delivered |
|---|---|---|---|
| A3 Clipboard history | Feature Agent A3 | `feat/a3-clipboard` (`79b3051`) | `ClipboardService`, bounded search, copy/insert facade, Windows insertion host, clipboard view model |
| A4 Snippets | Feature Agent A4 | `feat/a4-snippets` (`0eab8f6`) | `ansa-snippets`: model, library, placeholders, checked insertion, view model |
| A5 Scripts | Feature Agent A5 | `feat/a5-scripts` (`8555470`) | `ansa-scripts`: library, bounded streaming runner, Windows job-object tree kill, view model |
| A6 Window management | Feature Agent A6 | `feat/a6-windows` (`bedec61`) | `platform-api` window contract + Windows/macOS/X11 adapters, view model |
| A0 Integration | Integration | `phase-2/integration` | Providers, persistence, shell modes, poller, smoke stages, docs |

Merge order was adjusted to the actual dependency: A4 was merged first because
it depends only on the Phase 0 `PasteTarget`, which A3 did not change; A3 then
merged its service and host without touching the snippets branch. A5 and A6
merged independently. A0 integration followed. The planned A3-before-A4 order
was therefore not needed for the insert path, and no `PasteTarget` signature
changed after publication.

## Landed integration

### Search and commands

`CommandKind::Feature { namespace }` was added to the domain vocabulary so
first-party local features can join the existing provider path without abusing
`Builtin`. The four providers register with negative priorities
(`clipboard -40`, `snippets -30`, `scripts -20`, `windows -10`) so they are
consulted before the catalog, which otherwise fills the caller's result limit.
They deliberately return no rows for an empty query: the empty surface remains
the application catalog, and feature commands are discovered by typing their
name or keyword.

Management commands are always present:

```text
clipboard:manage  Clipboard History
snippet:manage    Snippets
script:manage     Scripts
window:manage     Switch Windows
```

Item commands reuse the provider's identity (`clipboard:<id>`,
`snippet:<32 hex>`, `script:<id>`, `window:<opaque id>`). Enter routes through
the same local feature executor as the explicit keyboard modes.

### Keyboard modes

Typing `clipboard`, `snippets`, `scripts` or `windows` opens a bounded list
mode. Up/Down (and Ctrl+N/P, Page Up/Down, Alt+Home/End) move within it; Enter
acts; Ctrl+Shift+C copies; Escape clears the mode; typing leaves it. The modes
are rendered by the shell but hold no GPUI state in the feature crates.

Inline commands avoid a half-built multi-field editor:

- snippets: `new <name> :: <body>`, `delete <name>`
- scripts: `new <name> :: <program> [args]`, `delete <name>`, `cancel`
- clipboard: `delete <id>`, `clear`, `pause`, `resume`, `private on|off`
- windows: append `| left`, `right`, `top`, `bottom`, `center`, `max`, `min`,
  `restore`, `next`, `prev`; the default is focus

### Persistence and capture

- Snippets and scripts persist one record per item in the existing revisioned
  `feature.snippet` / `feature.script` generic namespaces with compare-and-swap
  updates. Corrupt or duplicate records are skipped and reported.
- Clipboard history is sealed through the vault in
  `<data-dir>/clipboard-history`. Windows opens a message-only clipboard
  listener and keeps a 700 ms fallback poll while the launcher runs (never in
  fixture/smoke runs); macOS/Linux use the poll only. `pause` and `private` are stored
  in revisioned settings and re-applied before the first poll, so a restart
  cannot capture the clipboard item that was copied while private mode was on.
  Private mode replaces the provider snapshot with the management command only,
  so stale previews cannot leak through global search.
- Insertion always copies first through the shared checked transaction. A
  captured Windows target enables the automatic attempt; without a target (and
  on macOS/Linux where the host reports unsupported) the shell writes the copy
  and says “paste manually”. `Inserted` is never claimed without destination
  evidence.

## Snippets and Scripts surfaces

Root search merges indexed providers by text-match tier before applying the
result limit. A named command can beat an incidental clipboard excerpt, while
exact clipboard matches remain searchable. Usage breaks ties after text
relevance. Rows and action menus share typed icons and action labels; application
artwork uses the native icon cache, and clipboard images reuse the bounded local
preview cache. Clipboard file lists have a file-list glyph and metadata, but
replaying them to the operating-system clipboard is unsupported.

Both features now use a Raycast-style split surface instead of the generic
feature list:

- The search field filters a scrollable list of snippets or script commands.
  The detail pane shows snippet content and metadata, or the selected script's
  command, working directory, status and bounded output.
- The shared footer keeps context and shortcuts in place. Collection feedback
  appears briefly above it and script output stays in the detail pane.
- Searchable Actions: Insert/Copy/Edit/Duplicate/New/New from Clipboard/Delete
  for snippets; Run/Cancel/Edit/Duplicate/New/Clear Output/Delete for scripts.
  Deletion asks for confirmation.
- Editors have two columns with a stacked fallback, Tab/Shift+Tab navigation,
  Ctrl+Enter to save, and Escape to go back. Back, Cancel, Escape and Ctrl+Q
  confirm before discarding a modified draft.
- The snippet body takes focus first. Ctrl+K opens the supported placeholder
  picker. In Tags, Enter commits tags and Ctrl+Backspace removes the last chip.
  Bodies are plain text and preserve real line breaks and literal backslashes.
- The script editor starts at Program. Ctrl+O opens the native picker from
  Program or Working directory. The preview uses the same argument parser as
  Save and never runs the command.
- Snippet creation/insertion uses the existing placeholder expansion and
  copy-first insertion transaction. Script runs use the existing supervised
  runner and stream stdout/stderr into the right pane. Enter cancels the active
  run when its script is selected; the Actions menu can cancel it from another
  selection. Script arguments support quotes and backslash escapes without
  invoking a shell.
- Raycast parity not claimed: keyword expansion in other applications, tag
  autocomplete, script environment editing/filesystem script folders and
  unbounded console history are not implemented.

## Exit-criteria evidence

| Criterion | Evidence | Honest limit |
|---|---|---|
| Copy text → history → search → paste/copy fallback | `ClipboardService` tests (capture, bounds, lock/private gating, copy-only/insertion transaction), provider tests and a 54-stage interaction smoke that opens the clipboard mode. | A real `Ctrl+C` → poll → real paste into another application was not executed as an automated acceptance run. Capture is polling, not an OS listener. Destination evidence is unavailable, so automatic insertion reports `Unverified`. |
| Create snippet → placeholders resolve → copy/insert | 20 `ansa-snippets` tests (CRUD, payloads, every placeholder, error-without-paste, fake `PasteTarget`), 3 alpha persistence tests, UI smoke, and a live create/insert check. | The desktop has a split list/detail surface with a four-field editor. Real OS paste remains manual. |
| Run script → output streams → cancel kills process tree | 17 `ansa-scripts` tests, including a real `cmd` stdout/stderr run, bounded/truncation behavior, and a real PowerShell→`ping` cancellation that verifies both child and grandchild PIDs are gone. UI run/cancel and console wiring compile and are exercised by mode smoke; the runner uses a Windows Job Object with a reported `taskkill`/direct fallback. | The UI smoke does not execute a real script; runner tests do. The Unix process-group branch is compile-only on this host. Scripts are not sandboxed. |
| Focus/snap/move on Windows, macOS, X11; Wayland unsupported | 66 `platform-api` tests (geometry, parsing, Wayland detection, X11 pure helpers), 144 `platform-windows` tests, and the ignored live Windows enumeration test passed. Windows actions verify post-action foreground/geometry. | macOS and X11 paths were cross-target compile-checked only; no live macOS/X11 window was manipulated. Wayland returns explicit unsupported before any X11 call. |

## Validation run

Windows, Rust 1.99.1, `--locked --offline`:

```text
cargo fmt --all                                             clean
cargo test --workspace --no-fail-fast                        all result lines passed
cargo clippy --workspace --all-targets -- -D warnings        exit 0
cargo run -p ansa-desktop -- --smoke-test                   exit 0
cargo run -p ansa-desktop -- --interaction-smoke-test       exit 0, 54 stages
```

Focused package counts from the final tree:

```text
ansa-clipboard       113 passed, 2 ignored (plus public API 5, vault 3, doctest 1)
ansa-snippets         20 passed
ansa-scripts          17 passed
ansa-platform-api     66 passed
ansa-platform-windows 144 passed, 2 ignored
ansa-alpha            30 unit + 11 integration + 6 catalog passed
ansa-ui-gpui          58 passed
```

The ignored clipboard tests are manual native probes. The ignored
`platform-windows` test is the live window enumeration probe; it passed when run
explicitly with `--ignored`. Cross-target `cargo check` for
`x86_64-unknown-linux-gnu` and `x86_64-apple-darwin` passed for
`ansa-platform-api` in the A6 report.

## Clipboard History surface (28 November)

The clipboard mode was rebuilt as a dedicated split surface rather than a
generic feature list:

- Header: back control, autofocus filter field (`Type to filter entries…`) and
  an `All Types` dropdown (All Types / Text / Link / Image).
- Left pane (~292 px): newest-first scrollable rows with Today / Yesterday /
  date groups, per-type icons, single-line ellipsized labels, pin marker and a
  clear selection highlight.
- Right pane: selected-item preview above an Information section with aligned
  Source, Type, Characters, Words, Dimensions (when known), URL (links) and
  copied-time rows. Source shows the app's display name and icon; Windows broker
  processes such as `RuntimeBroker` are not shown as the source, so those rows
  use only the generic window icon.
- Text: document icon, wrapping monospace preview, exact metadata character
  count and a word count over the bounded preview (64 KiB cap).
- Link: detected locally from an `http(s)://` first line. Selecting a link
  starts a bounded network fetch for `<title>`/OpenGraph title, description,
  site name, OpenGraph image and favicon. When an OpenGraph image is available
  the card is image-only (no duplicated title/description); otherwise it shows
  the fetched favicon, title, description and URL, with the local domain/URL
  card as the loading/failure fallback. Text metadata is delivered first and
  images arrive afterwards in parallel, so the card is useful before images
  finish. A newly copied HTTP(S) link is prefetched once, and opening the
  history prefetches up to eight visible link rows (bounded session cache of 32
  URLs, at most eight in flight) so switching rows is usually instant; the whole
  history is never fetched. Public HTTP(S) hosts and ports only; private,
  loopback and link-local targets are refused on the initial request and on
  every redirect. Timeout, redirects, HTML size and image size are bounded;
  the HTML read stops at the end of the head when present, and OpenGraph artwork
  can appear before the favicon. Images are resized to at most 512 px before
  rendering. DNS rebinding and hostile metadata remain residual risks; treat
  all fetched strings as untrusted display text. Results are cached in memory
  for the session only.
- Image: Windows seals the original registered PNG, CF_DIB, or CF_DIBV5
  representation with its original dimensions. Snipping Tool usually appears
  as the clipboard owner; when Windows flushes the offer first, a bounded
  foreground-overlay hint attributes the next ownerless image to Snipping Tool.
  An identical ownerless flush of the same bytes is folded into the existing
  row instead of adding a duplicate. Only the fitted preview is resized
  (at most 1280 px on its longest side). A background worker opens and
  decodes the original, prewarming three recent images and keeping up to six
  thumbnails in memory. Copy and Enter restore the stored representation via Win32.
  Original images count toward the history quota (40 MiB per image, 64 MiB
  total by default on Windows; volatile storage has a lower encoded budget).
  Oversized images are skipped. Earlier downscaled PNG entries still work,
  but their original pixels are unavailable.
- Footer: `Clipboard History`, `Copy and Close ↵` and `Actions Ctrl+K`.
- Keyboard: Up/Down update the preview, Enter copies and dismisses the
  launcher, and Esc closes the overlay or leaves the mode. Copying from history
  moves the existing row to the top. Repeated copies of identical content from
  the same identified app share a row and show **Times copied**, **Last copied**
  and **First copied**. Ctrl+K opens
  a keyboard action menu (Copy and Close, Copy, Pin,
  Delete, Clear, Pause, Private, Filter, Refresh). The dropdown is also
  clickable.

Day grouping and copied times use UTC because the launcher has no local-time
dependency; a user near midnight may see a UTC-based boundary. Image capture is
implemented on Windows only; macOS/Linux still report image capture as
unsupported, and image insertion is not implemented on any platform.

## Reference comparison: asyar clipboard images

Checked `github.com/Xoshbin/asyar` (MIT/Apache-2.0) for its image clipboard
approach. Relevant differences:

- Asyar uses `arboard` for cross-platform image access. Ansa uses Win32
  for image capture and copy.
- Asyar's clipboard plugin writes every image to an app-data PNG file keyed by
  a hash, then moves it to a per-item cache file and stores that path in the
  history row. Ansa keeps the original image inside the vault-sealed history
  envelope instead; there is no plaintext image file or path in metadata.
- Asyar loads the image asynchronously from the file into a blob URL and shows
  a loading state. Ansa decrypts the selected original and generates a bounded
  thumbnail for display.
- Asyar prefers file references over image data because macOS screenshot tools
  often place a file reference on the pasteboard. Ansa also checks file lists
  before images and before text.
- Asyar records image dimensions and byte size in metadata and renders
  `object-contain` with a rounded border; Ansa records dimensions, labels rows
  `Image (W×H)` and fits the preview without cropping.

## First dogfood follow-up (28 November)

Four issues found in the first manual pass were fixed:

- **Private mode leaked across a restart.** Pause/private were session-only, so
  a restart resumed capture and the still-current private clipboard item was
  stored on the first poll. Both flags are now persisted as revisioned settings
  (`clipboard_paused`, `clipboard_private`) and re-applied before the first
  poll. Items already captured before the fix remain in history; select one and
  use `delete` (no id) to remove it.
- **Minimized windows reported “display unknown”.** A minimized window reports
  an off-screen iconic rectangle, so bounds-intersection could not identify its
  monitor. The Windows adapter now falls back to
  `MonitorFromWindow(MONITOR_DEFAULTTONEAREST)`.
- **Search results said only “Feature”.** `CommandKind::Feature` now labels its
  known namespaces as Clipboard, Snippet, Script and Window.
- **Global script search showed no output.** Starting a script from the global
  search path now opens the scripts mode before starting the run, so the
  streamed console is visible. Clipboard/snippet commands remain one-shot actions
  and report their status line without changing modes.

## Residual risks and follow-ups

- No physical keyboard, screen-reader, real IME, or real destination-evidence
  acceptance run for any feature.
- Clipboard capture is a poll and has no OS lock-event forwarding yet. File-list
  insertion and image capture are unsupported.
- Automatic insertion is opt-in, Windows-only in practice, and reports
  `Unverified` because `observe_insertion` has no destination oracle.
- Snippet `{uuid}` without a caller value is deterministic per context, not
  random; `{clipboard}` is supplied at expansion time and never stored.
- Scripts run with the user's privileges and are not sandboxed. Cancellation is
  bounded and best-effort for processes that escape the job/process group.
- macOS window focus/placement depends on Automation/Accessibility permission;
  denial is reported, not retried. X11 placement is WM-dependent and reported as
  `Unverified` unless the post-action read confirms it.
- The explicit mode list is bounded and rendered without virtualization (200
  rows maximum). Large-history performance is not measured.
- Script arguments support single/double quotes and backslash escapes, but
  there is no shell interpretation.
- Script environment editing, keyword expansion outside Ansa, tag autocomplete
  and bounded-to-unbounded console history are still future work.
- Feature rows use generic command kinds; drag/drop, multi-select, rich
  previews, pinned-snippet ordering and script environment editing are not
  implemented.
- No cross-platform native acceptance, no installer and no two-week dogfood
  evidence.
