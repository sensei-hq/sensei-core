# Tasks: svelte-component-symbol

Baselines (2026-12-12): indexer lib suite green with
`SENSEI_FRONT_ENDS` set (1007+ passed). Zero-errors: red pin flip
first (assert Function → fails on Module), then green.

## 1. Red

- [ ] 1.1 svelte.rs tests: flip the no-script pin to
  `SymbolKind::Function`; add with-script pin (symbols[0] Function,
  name=file stem, Public). Run svelte tests → red.

## 2. Green

- [ ] 2.1 svelte.rs: replace `file_module` insertion with the
  component symbol (Function/Public/whole-file, same FQN+name).
  Run svelte tests green; `grep file_module crates/indexer/src/lang/svelte.rs` empty.
- [ ] 2.2 Store: extend `module_node_id_by_file` (graph.rs:786) to
  `(kind='module' OR fqn LIKE '%·mod')` + doc comment; store suite
  green. (`list_indexed_files`/`assign_quality_roles` population
  changes accepted per design — no code change.)
- [ ] 2.3 Full `sensei-indexer` lib suite green (with
  `SENSEI_FRONT_ENDS`); clippy/fmt clean. Ignored-harness numbers
  may move (denominator/by_kind) — suite green is the gate.

## 3. Gates, PR, release

- [ ] 3.1 `make test-fast` (core) green.
- [ ] 3.2 PR core develop → merge; `make release-core v=0.29.10`;
  close core #26.
