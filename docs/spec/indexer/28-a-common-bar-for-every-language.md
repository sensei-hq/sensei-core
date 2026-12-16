---
name: A common bar for every language
description: One measured table, the same rows for every language — calls, references, inheritance, ownership, types, identity, R8 patterns — replacing a capability matrix that claims what it never measured
date: 2026-12-02
status: current
issue: "#588"
---

# A common bar for every language

## The gap

Nothing says, per language, how much of the graph a reader can trust. What exists is partial:

| Measure | Covers | Per language? | What it misses |
|---|---|---|---|
| Placement floor (`quality/placement.rs`, nightly) | calls and references, ≥ 90% per language × package × edge kind | yes, but only Rust, TS/JS and Svelte (the languages with a compiler engine) | inheritance, ownership, types; every other language |
| R8 (`quality/acceptance.rs`) | the facts the seven patterns need, and Facade + Adapter derived from the graph alone | **no** — counted over the whole corpus | a bar of "more than zero" in aggregate: one language emitting inheritance hides another emitting none |
| Import ratchet (`an_import_named_target_resolves`) | imports | yes, ratcheted at what was measured | everything but imports |
| `lang::capability_matrix()` | parses, fqn, scope, inheritance | per language | **hard-coded `true`**: a claim, never a measurement |

So pattern identification (R8) can silently fail for a language: Kotlin could emit no `implements` edges and every
"which classes implement X" answer would read as a fact about the code.

The repository's own corpus also limits what can be measured: it holds Rust, TypeScript and Svelte. Java, Python, C#,
PHP, C and SQL are production languages (`lang::PRODUCTION_LANGUAGES`) with no corpus here at all.

## The bar

One table, the same rows for every language, measured over that language's corpus. A row is a share (or a count where
a share makes no sense) with a threshold; a language passes the bar when every row meets it.

| # | Row | Measured as | Threshold |
|---|---|---|---|
| B1 | Calls placed | placed / (placed + missed), the placement floor's definition | ≥ 99% with a compiler engine, ≥ 90% without |
| B2 | References placed | reads, writes, constructions, type uses; same definition | as B1 |
| B3 | Imports resolved | `an_import_named_target_resolves`' population | ≥ 99% |
| B4 | Inheritance resolved | `Extends` / `Implements` / `TraitImpl` relations whose target is a declaration the scan holds (or an external, named) | ≥ 99% |
| B5 | Member ownership | members with an `Owns` relation from their type | 100% |
| B6 | Declared types | fields, parameters and returns carrying `DeclaredType::Stated`, where the language states them | ≥ 95% of the stated ones |
| B7 | Construction edges | `Constructs` references emitted | > 0 per 1k lines, and placed per B2 |
| B8 | One identity per symbol | A7: no two declarations mint one fqn | 0 collisions |
| B9 | Patterns derivable | R8's fact union emitted **in this language**, and Facade + Adapter derived from its graph alone | every fact > 0 |

Thresholds are the target, not today's measurement. Where a language is below one today, the bar records a ratchet at
the measured value with the issue that closes it — never a silent lower threshold.

## The corpus

A pinned corpus per language: a small public repository (or a few) that uses the language's OO features — classes,
interfaces, inheritance, generics, constructors, statics — vendored as a fixture or fetched at a pinned commit by the
nightly job. This repository's own source stays the Rust, TS/JS and Svelte corpus.

- Licence-compatible, public, no client code (never a path from a watched root).
- Pinned by commit so a number moves only when the indexer does.
- Sized for the nightly budget: a few thousand lines each.

## What changes

1. **`quality/bar.rs`**: one harness that runs B1–B9 per language over its corpus and prints the table (every row,
   every language, whether or not it occurred — the acceptance report's rule).
2. **Per-language assertions**: a language below a threshold fails the nightly run unless it carries a recorded
   ratchet.
3. **`capability_matrix()` reports the measured values**, read from the last bar run, instead of `true`. The API's
   `languageCapabilities` and the app show what is measured.
4. **The reachability rule in `CLAUDE.md`** ("trust the graph for 'X has no callers' only at Rust's bar") becomes: trust
   it for a language that passes B1, B2 and B8. Its figures (TS 52.9%, C# 8.9%) are stale and go.

## Acceptance

- The bar table prints for every production language, with every row.
- A language with zero inheritance edges fails B4/B9 even when another language has thousands.
- `capability_matrix()` has no hard-coded `true`.
- Removing a language's `Implements` emission fails the nightly run, naming that language and row.
