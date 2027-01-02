//! Indexing performance benches (sensei-core#94).
//!
//! Three shapes, each over THIS repository's Rust corpus
//! (`corpus_rust_sources`, read once outside timing):
//!
//! - `cold_scan` — the full two-pass read (parse + walk + type homes +
//!   resolution ladder) over every corpus file, no database. This is the
//!   cost a cold index pays per file-set before anything is stored.
//! - `incremental_one_file` — the same read over a single median file:
//!   the per-file cost an incremental watcher update pays (plus its
//!   resolve pass over one file, no world joins).
//! - `query_type_homes` — 1000 `TypeHomes::lookup` calls against homes
//!   built from a cold read: the in-memory question every resolution
//!   rung and caller-graph query asks repeatedly.
//!
//! Budgets live in `benchmarks/budgets.tsv` and are enforced nightly by
//! `.github/workflows/perf-budgets.yml` via `scripts/check-budgets.py`.
//! Budgets are measured × headroom (shared CI runners are slower and
//! noisier than a dev machine); the measured values and the machine are
//! recorded in the TSV header. A budget breach is a regression to
//! investigate, not a number to bump silently — raising one is a commit
//! that says why.

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

use sensei_indexer::lang::TypeHomes;
use sensei_indexer::quality::bar::read_files;

fn corpus() -> Vec<(String, String)> {
    sensei_indexer::corpus_rust_sources()
}

fn cold_scan(c: &mut Criterion) {
    let files = corpus();
    let n = files.len();
    c.bench_function("cold_scan", |b| {
        b.iter(|| black_box(read_files("sensei-core", black_box(&files))));
    });
    let _ = n;
}

fn incremental_one_file(c: &mut Criterion) {
    let files = corpus();
    // A median-size file: sort by byte length, take the middle. Recomputed
    // per bench run (outside timing) so corpus growth does not silently
    // change what "one file" means.
    let mut by_size: Vec<&(String, String)> = files.iter().collect();
    by_size.sort_by_key(|(_, text)| text.len());
    let one = by_size[by_size.len() / 2].clone();
    c.bench_function("incremental_one_file", |b| {
        let single = vec![one.clone()];
        b.iter(|| black_box(read_files("sensei-core", black_box(&single))));
    });
}

fn query_type_homes(c: &mut Criterion) {
    let files = corpus();
    let reads = read_files("sensei-core", &files);
    let homes = TypeHomes::of(
        reads
            .iter()
            .flat_map(|r| r.facts.symbols.iter().map(|s| (r.package.as_str(), s))),
    );
    // A workload of (package, type) pairs drawn from the corpus itself —
    // real symbol names, not invented ones.
    let workload: Vec<(String, String)> = reads
        .iter()
        .flat_map(|r| {
            r.facts
                .symbols
                .iter()
                .filter(|s| matches!(s.kind, sensei_model::model::code_graph::facts::SymbolKind::Struct | sensei_model::model::code_graph::facts::SymbolKind::Class))
                .map(|s| (r.package.clone(), s.name.clone()))
        })
        .take(1000)
        .collect();
    c.bench_function("query_type_homes_1000", |b| {
        b.iter(|| {
            let mut hits = 0usize;
            for (package, ty) in &workload {
                if !matches!(
                    homes.lookup(black_box(package), black_box(ty)),
                    sensei_indexer::lang::Home::Unstated
                ) {
                    hits += 1;
                }
            }
            black_box(hits)
        });
    });
}

criterion_group!(benches, cold_scan, incremental_one_file, query_type_homes);
criterion_main!(benches);
