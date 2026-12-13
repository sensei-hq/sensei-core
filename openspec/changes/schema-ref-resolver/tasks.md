# Tasks: schema-ref-resolver

Baselines (2026-12-13): no resolver exists; unplaced refs are
reported and dropped. Red = the fixture test below fails (no
`schema_refs` row after the barrier).

## 1. Red

- [x] 1.1 `handlers/process.rs` fixture test: FK file processed
  before its target file; after the terminal barrier a
  `schema_refs` row joins them. Fails today.

## 2. Green

- [x] 2.1 DDL `schema_pending_refs` (+ design.yaml entry if the
  snapshot gate requires it).
- [x] 2.2 Store: pending insert on miss + clear-loop delete +
  `resolve_pending_refs`.
- [x] 2.3 Engine: resolver call at the terminal barrier (fail-open).
- [x] 2.4 Fixture test green; never-described target stays pending.

## 3. Gates, release

- [x] 3.1 Store + engine suites; `make test-fast`; clippy/fmt.
- [ ] 3.2 `make release-core v=patch`; close core #29 (sensei
  companion: `playwright-kernel-disposition`).
