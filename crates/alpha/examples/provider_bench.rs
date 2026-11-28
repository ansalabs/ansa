//! A reproducible microbenchmark of the launcher's provider search path.
//!
//! This measures the same calls the GPUI shell makes on every text change:
//! `Engine::set_query` -> `FeatureRegistry::search_with` (catalog provider) ->
//! `Engine::apply_batch` -> the first `Engine::results()` read. It excludes
//! GPUI rendering and physical input/display latency.
//!
//! Run:
//! `cargo run --release --locked --offline -p ansa-alpha --example provider_bench`
//! Add `--jsonl` for one metadata, 500 sample and one summary line.
//! Add `--assert-p95-us 50000` to fail when the p95 exceeds the budget.

use ansa_alpha::{CatalogSearchProvider, FeatureRegistry};
use ansa_core::Engine;
use ansa_domain::{BuiltinCommand, Command, CommandId, CommandKind};
use std::{hint::black_box, time::Instant};

const ROUNDS: usize = 110;
const WARMUP_ROUNDS: usize = 10;
const BUDGET_MICROS: u128 = 50_000;

fn corpus() -> Vec<Command> {
    (0..10_000)
        .map(|i| {
            Command::new(
                CommandId::new(format!("fixture:command-{i:05}")).unwrap(),
                format!("Project {i:05} Terminal"),
                CommandKind::Builtin(BuiltinCommand::About),
            )
        })
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let jsonl = args.iter().any(|arg| arg == "--jsonl");
    let asserted_budget = args
        .iter()
        .position(|arg| arg == "--assert-p95-us")
        .and_then(|index| args.get(index + 1))
        .map(|value| {
            value
                .parse::<u128>()
                .unwrap_or_else(|_| panic!("--assert-p95-us must be an integer, got {value:?}"))
        });

    if jsonl {
        println!(
            "{{\"kind\":\"metadata\",\"corpus\":\"project-terminal-v1\",\"commands\":10000,\"samples\":500,\"warmup\":50,\"path\":\"set_query+provider+apply_batch\",\"os\":\"{}\",\"arch\":\"{}\",\"debug_assertions\":{},\"unit\":\"microseconds\"}}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            cfg!(debug_assertions)
        );
    }

    let commands = corpus();
    let mut engine = Engine::new(commands.clone());
    let mut registry = FeatureRegistry::new();
    registry.register_provider(CatalogSearchProvider::new(engine.catalog().to_vec()));

    let queries = [
        "terminal",
        "Project 0042",
        "pj042",
        "missing-xyz",
        "Project 09999 Terminal",
    ];
    let mut times = Vec::new();
    for round in 0..ROUNDS {
        for (case, query) in queries.iter().enumerate() {
            let start = Instant::now();
            let token = engine.set_query(query);
            let results =
                registry.search_with(engine.query(), engine.signals(), engine.catalog().len());
            let accepted = engine.apply_batch(
                token,
                results.into_iter().map(|result| result.command).collect(),
            );
            assert!(accepted, "the current query token must accept its batch");
            black_box(engine.results().len());
            if round >= WARMUP_ROUNDS {
                let micros = start.elapsed().as_micros();
                times.push(micros);
                if jsonl {
                    println!(
                        "{{\"kind\":\"sample\",\"iteration\":{},\"query_case\":{},\"micros\":{micros}}}",
                        round - WARMUP_ROUNDS,
                        case
                    );
                }
            }
        }
    }

    assert_eq!(times.len(), 500);
    times.sort_unstable();
    let p50 = times[times.len() / 2];
    let p95 = times[times.len() * 95 / 100];
    let p99 = times[times.len() * 99 / 100];
    if jsonl {
        println!(
            "{{\"kind\":\"summary\",\"p50_micros\":{p50},\"p95_micros\":{p95},\"p99_micros\":{p99}}}"
        );
    } else {
        println!("Synthetic corpus: 10,000 commands; 500 measured queries, 50 warmup queries");
        println!(
            "set_query + provider merge + engine batch (microseconds): p50={p50} p95={p95} p99={p99}"
        );
        println!(
            "Not physical input latency, frame time, filesystem search or display latency; excludes GPUI rendering."
        );
    }

    if let Some(budget) = asserted_budget {
        if p95 > budget {
            eprintln!("provider_bench: p95 {p95} us exceeds the asserted budget of {budget} us");
            std::process::exit(1);
        }
        eprintln!("provider_bench: p95 {p95} us is within the asserted budget of {budget} us");
    } else if p95 > BUDGET_MICROS {
        eprintln!(
            "provider_bench: warning: p95 {p95} us exceeds the Phase 1 budget of {BUDGET_MICROS} us"
        );
    }
}
