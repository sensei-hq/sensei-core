# Tasks: markdown-adapter-flip

Baselines (2026-12-12): doc parity tests in
`handlers/process.rs` green via v1; no markdown in registry.
Red = adapter tests against the absent adapter + parity
tests that must survive the flip.

## 1. Red

- [ ] 1.1 `lang/markdown.rs` tests: Doc file symbol, nested
  Section symbols (joined names), Rationale symbols, Mentions
  references. Fail (module absent).

## 2. Green

- [ ] 2.1 Model: `Language::Markdown`,
  `SymbolKind::{Doc, Section, Rationale}`, `RefKind::Mentions`
  (+ label matches compiler-enumerated).
- [ ] 2.2 Adapter `lang/markdown.rs` (doc_indexer reuse) +
  Descriptor/registry entry (not yet production).
- [ ] 2.3 Persist kind labels/holds arms (Doc/Section/Rationale).
- [ ] 2.4 Flip: `PRODUCTION_LANGUAGES += Markdown`; router doc
  arm → `rst|adoc|txt`. Parity tests in `handlers/process.rs`
  green through v2.

## 3. Gates, release

- [ ] 3.1 Indexer + engine suites; `make test-fast`; clippy/fmt.
- [ ] 3.2 `make release-core v=patch`; close core #17
  (sensei companion: `dead-code-closeout`).
