# Phase 1 core launcher

Status: implemented 2026-11-28. This is the Week 1 slice: keyboard-first
summon/search/act/dismiss and the provider-backed fuzzy search path. It does
not enable clipboard history, snippets, scripts, agents, MCP, window actions or
file search.

## Workstreams and ownership

Two workstreams ran in parallel after the Phase 0 scaffold. File ownership from
[phase-0-scaffold.md](phase-0-scaffold.md) was preserved.

| Ticket | Owner | Files |
|---|---|---|
| Keyboard-first | Feature Agent A1 | `ui-gpui/src/{shell,input,navigation,smoke}.rs`, `platform-api/src/hotkey*`, `ui-components` |
| Fast fuzzy search | Feature Agent A2 | `search/**`, `alpha/src/catalog.rs`, `ui-gpui/src/views/results.rs` |

Merge order: the provider contract (the catalog provider and
`SearchQuery.signals`) was published before the shell consumed it. A2 then
replaced the provisional ranking with the indexed implementation. The shell
now ranks through `FeatureRegistry::search_with` and applies the bounded batch
to the engine, so later clipboard/snippet/script providers join the same path
without editing the shell.

## Provider contract

`SearchQuery` now carries a read-only `&SearchSignals` snapshot. The launcher
passes `Engine::signals()`, so favorites, usage and recency keep working and
private mode applies to every provider. `FeatureRegistry::search` remains the
diagnostic/CLI entry point with empty signals; `search_with` is the launcher
entry point.

`CatalogSearchProvider` is the first implementation:

- name `catalog`, priority `0`, always ready;
- owns an in-memory `CatalogIndex` rebuilt with the catalog;
- returns at most `query.limit` rows and never performs I/O;
- provider registration replaces an existing provider with the same name, so a
  catalog refresh cannot accumulate stale providers.

## Keyboard map

The focus deliberately stays in the query field.

| Action | Keys |
|---|---|
| Next / previous result | ↑ / ↓, Ctrl+N / Ctrl+P |
| Page down / up | Page Down / Page Up |
| First / last result | Alt+Home / Alt+End (also Ctrl+Home / Ctrl+End) |
| Act | Enter |
| Action panel | Ctrl+K |
| Close current layer | Escape |
| Copy target | Ctrl+Shift+C |
| Glass / theme | Ctrl+Shift+G / Ctrl+Shift+T |
| Quit | Ctrl+Q |

Plain Home/End stay with the text caret; the launcher uses the Alt/Ctrl
variants. The action panel supports the same first/last bindings. IME
composition blocks navigation and execution.

## Exit criteria

- **No-mouse journey:** the 47-stage synthetic interaction smoke covers
  `search → act → dismiss`, including First/Last, Ctrl+N/P, action panel
  first/last, provider-backed typed search, focus retention and truthful root
  dismissal. Native global-hotkey `summon` is exercised by the hotkey lifecycle
  tests and the startup smoke, but a real keypress is not simulated. This is
  synthetic widget/action routing, not a physical keyboard, real IME,
  screen-reader or focus-restoration run.
- **10k catalog p95 under 50 ms:** two release-mode gates run in CI.
  `cargo run --release --locked --offline -p ansa-search --example index_bench
  -- --assert-p95-us 50000` measures the indexed ranker; one local run measured
  p50 2,432 µs / p95 3,026 µs / p99 3,219 µs. `cargo run --release --locked
  --offline -p ansa-alpha --example provider_bench -- --assert-p95-us 50000`
  measures the actual shell path (`set_query` + provider merge + command
  cloning/de-duplication + `apply_batch` + first `results()` read); one local
  run measured p50 3,130 µs / p95 7,310 µs / p99 7,927 µs. Both exclude GPUI
  rendering, physical input and display latency; the index benchmark also
  excludes the one-time index build.
- **CI green:** workspace format, clippy, unit/integration tests, doctests,
  native desktop build and the synthetic smoke remain the gate. The search
  budget job is a separate, release-mode gate.

## Deliberate limits

- No new feature surface. Clipboard, snippets, scripts and file search still
  register no providers.
- No ranking-signal persistence; signals remain session-only.
- No accessibility or physical-keyboard claim. The default GPUI pin still has
  no accessibility bridge.
- The benchmark is a deterministic synthetic corpus, not a hardware-independent
  acceptance result.
