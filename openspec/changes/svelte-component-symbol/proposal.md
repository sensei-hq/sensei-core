# Proposal: svelte-component-symbol

## Why

Core #26 (UI walk 9): a `.svelte` file's own node is emitted by
`common::file_module` as `SymbolKind::Module` named after the file
(`crates/indexer/src/lang/svelte.rs` inserts it at symbols[0]; the
test at svelte.rs:282 pins `Module` for a no-script component).
CodeMap therefore cannot find the component itself — only functions
declared inside its script. A TSX function component
(`export function Foo()`) is a `Function` symbol findable by name
and kind; the Svelte equivalent deserves the same.

## What Changes

- The Svelte adapter emits the file's own symbol as
  **`SymbolKind::Function`** (same FQN, same name — the module name
  of the file, e.g. `Comp`), visibility `Public` (a component is
  exported by existing as the file's default), whole-file span —
  instead of `file_module`'s `Module`/`Private`. Everything else
  (script extraction, markup uses, import references, parenting by
  FQN) unchanged: resolution keys on FQN, not kind.
- Store: `module_node_id_by_file` (graph.rs:786) resolves a file
  only via `kind='module'` — extended to also match the `·mod`
  FQN suffix, so doc→`.svelte` links keep resolving. Population
  effects accepted and stated: `list_indexed_files` now includes
  `.svelte` files (correct — they hold a real symbol), and
  `assign_quality_roles` counts a component as a production node
  (correct — it is one).
- Tests updated: the no-script pin asserts `Function` + `·mod`
  suffix; a new pin asserts name + kind + visibility with a script
  block present.

## Non-goals

- No new `SymbolKind::Component` variant. Correction (depth
  review): `sensei.node_kind` DDL already contains `'component'`
  and the legacy graph reads/writes it — the real cost is a model
  `SymbolKind` variant plus its exhaustive matches and persist
  mappings. Churn still disproportionate; `Function` is the
  TSX-parity kind.
- Vue adapter unchanged (same smell, separate issue if wanted).
- No FQN changes: `…·Comp·mod` stays. Stored changes on rescan
  (identity `(folder_id, fqn)` updates in place): `nodes.kind`
  module→function, `props.symbol_kind` flips, `nodes.is_exported`
  false→true via Public (persist.rs:582/:586/:614).

## Acceptance

- svelte adapter tests green with the component findable as
  `Function` named by the file stem; full indexer suite green.
  Ignored quality harnesses' NUMBERS move (every `.svelte` node
  enters the barrier denominator; `by_kind` moves it Import→Call)
  — no assertion changes, suite stays green; stated, not hidden.
- `grep file_module` in svelte.rs returns nothing.
