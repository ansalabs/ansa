//! A reproducible synthetic benchmark for [`CatalogIndex`] ranking, not an
//! end-to-end UI budget.
//!
//! Run:
//! `cargo run --release --locked --offline -p ansa-search --example index_bench`
//! or with `--jsonl` / `--assert-p95-us 50000`.
//!
//! The corpus and query strings mirror `crates/core/examples/search_bench.rs`.
//! The index is built once before warmup, so measured rounds cover query
//! matching and ordering only: no catalog normalization, no input handling and
//! no display.
use ansa_domain::{BuiltinCommand, Command, CommandId, CommandKind};
use ansa_search::{CatalogIndex, SearchSignals};
use std::{hint::black_box, time::Instant};

const COMMANDS: usize = 10_000;
const WARMUP_ROUNDS: usize = 10;
const MEASURED_ROUNDS: usize = 100;

fn main() {
    let mut jsonl = false;
    let mut assert_p95_us = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--jsonl" => jsonl = true,
            "--assert-p95-us" => {
                let Some(value) = args.next() else {
                    eprintln!("index_bench: --assert-p95-us requires a microsecond value");
                    std::process::exit(2);
                };
                let Ok(value) = value.parse::<u64>() else {
                    eprintln!("index_bench: invalid --assert-p95-us value {value:?}");
                    std::process::exit(2);
                };
                assert_p95_us = Some(value);
            }
            other => {
                eprintln!(
                    "index_bench: unknown argument {other:?}\n\
                     usage: index_bench [--jsonl] [--assert-p95-us N]"
                );
                std::process::exit(2);
            }
        }
    }

    let commands: Vec<Command> = (0..COMMANDS)
        .map(|i| {
            Command::new(
                CommandId::new(format!("fixture:command-{i:05}")).unwrap(),
                format!("Project {i:05} Terminal"),
                CommandKind::Builtin(BuiltinCommand::About),
            )
        })
        .collect();
    let queries = [
        "terminal",
        "Project 0042",
        "pj042",
        "missing-xyz",
        "Project 09999 Terminal",
    ];
    let samples = MEASURED_ROUNDS * queries.len();

    if jsonl {
        println!(
            "{{\"kind\":\"metadata\",\"example\":\"index_bench\",\"corpus\":\"project-terminal-v1\",\"commands\":{COMMANDS},\"samples\":{samples},\"warmup\":{},\"os\":\"{}\",\"arch\":\"{}\",\"debug_assertions\":{},\"unit\":\"microseconds\"}}",
            WARMUP_ROUNDS * queries.len(),
            std::env::consts::OS,
            std::env::consts::ARCH,
            cfg!(debug_assertions)
        );
    }

    // Built once: measured rounds must not include normalization work that a
    // real caller performs only when the catalog changes.
    let index = CatalogIndex::new(&commands);
    let signals = SearchSignals::new();
    let limit = commands.len();

    let mut times = Vec::with_capacity(samples);
    for round in 0..(WARMUP_ROUNDS + MEASURED_ROUNDS) {
        for (case, query) in queries.iter().enumerate() {
            let start = Instant::now();
            let results = index.rank_bounded(&commands, query, &signals, limit);
            black_box(&results);
            if round >= WARMUP_ROUNDS {
                let micros = start.elapsed().as_micros() as u64;
                times.push(micros);
                if jsonl {
                    println!(
                        "{{\"kind\":\"sample\",\"iteration\":{},\"query_case\":{case},\"micros\":{micros}}}",
                        round - WARMUP_ROUNDS
                    );
                }
            }
        }
    }

    times.sort_unstable();
    let p50 = percentile(&times, 50);
    let p95 = percentile(&times, 95);
    let p99 = percentile(&times, 99);

    if jsonl {
        println!(
            "{{\"kind\":\"summary\",\"p50_micros\":{p50},\"p95_micros\":{p95},\"p99_micros\":{p99}}}"
        );
    } else {
        println!(
            "Synthetic corpus: {COMMANDS} commands; {samples} measured queries, {} warmup queries",
            WARMUP_ROUNDS * queries.len()
        );
        println!(
            "CatalogIndex::rank_bounded query + ranking (microseconds): p50={p50} p95={p95} p99={p99}"
        );
        println!(
            "Not physical input latency, frame time, filesystem search, or display latency; \
             it excludes catalog normalization because the index is built once."
        );
    }

    if let Some(budget) = assert_p95_us {
        if p95 > budget {
            eprintln!("index_bench: p95 {p95} us exceeds the asserted budget of {budget} us");
            std::process::exit(1);
        }
        eprintln!("index_bench: p95 {p95} us is within the asserted budget of {budget} us");
    }
}

fn percentile(sorted: &[u64], percentile: usize) -> u64 {
    debug_assert!(!sorted.is_empty());
    let index = (sorted.len() * percentile / 100).min(sorted.len() - 1);
    sorted[index]
}
