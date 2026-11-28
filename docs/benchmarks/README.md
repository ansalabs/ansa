# Synthetic search traces

Generate a JSON-lines trace using the existing, fixed `project-terminal-v1` corpus:

```powershell
cargo run --release --locked -p ansa-core --example search_bench -- --jsonl > docs/benchmarks/search-local.jsonl
```

Each run includes metadata, 500 individual query/rank/result-cloning timings and a percentile summary, after 50 warmup queries. Query-case indices map to the example's five fixed synthetic strings, not user searches. Timing stops before writing each sample; output overhead can still affect subsequent samples. Record machine/OS/power/toolchain alongside the trace before comparing runs.

## Indexed catalog ranking

The indexed ranker has its own trace with the same `project-terminal-v1` corpus and query cases:

```powershell
cargo run --release --locked --offline -p ansa-search --example index_bench -- --assert-p95-us 50000
```

`--jsonl` emits metadata, 500 per-query samples and a summary in microseconds. The `CatalogIndex` is built once before 50 warmup queries and the 500 measured samples, so the timings cover query matching and ranking only (no catalog normalization, which a real caller pays when the catalog changes).

The shell path adds provider merging, command cloning, registry de-duplication and the engine batch/selection reconciliation:

```powershell
cargo run --release --locked --offline -p ansa-alpha --example provider_bench -- --assert-p95-us 50000
```

It measures `Engine::set_query` -> `FeatureRegistry::search_with` -> `Engine::apply_batch` -> the first `Engine::results()` read on the same corpus. It still excludes GPUI rendering, physical input and display latency, and it does not close the framework/performance gate.

These artifacts are not end-to-end input/display latency, frame work, summon latency, filesystem search, idle power or process-tree memory measurements. They do not close the framework/performance gate. Checked-in traces are historical observations, not hardware-independent guarantees. The Phase 1 CI job does assert the coarse budget `p95 <= 50 ms` for the release-mode indexed ranker on the synthetic corpus; that gate catches gross regressions, not runner-to-runner variance or end-to-end latency.
