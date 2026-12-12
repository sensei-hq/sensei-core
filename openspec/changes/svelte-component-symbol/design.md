# Design: svelte-component-symbol

## The symbol

`svelte.rs` today (after `read_component`):

```rust
found.symbols.insert(0, super::common::file_module(from, javascript::module_name_of(source.module), source.text));
```

`file_module` (common.rs:38) builds `kind: Module, visibility:
Private, span: whole_file, declared_type: Unstated, params: []`.

Replacement: build the same symbol inline in svelte.rs with
`kind: Function, visibility: Public`, span via
`common::whole_file` (common.rs:58 — reused, not duplicated).
Name and FQN unchanged (`module_name_of`; `from` is the file FQN).
`Public` because a component is exported by being the file.
Parity is kind-only: `params` empty, `declared_type: Unstated`
(unlike TS functions, which carry stated types) — same as
`file_module` had. Confirmed (depth review): no visibility-keyed
derivation exists in the indexer (`.visibility` reads are
writes/tests only); the symbol carries no `Owns` either way.

**Deliberate mismatch, guarded:** the FQN keeps its `·mod` suffix
(`Reach::Mod`) while every other `Function` mints `Reach::Item`.
Safe because resolution keys on FQN strings (resolve.rs:529) and
the reconcile brake subtracts by identity (reconcile.rs:389) —
and the pin asserts the `·mod` suffix so it stays deliberate.

## Why Function, not a new Component kind

- TSX parity: `export function Foo()` and arrow components in TS
  are `Function` (javascript.rs:1821/:2490); CodeMap search by
  name/kind already understands it.
- `sensei.node_kind` DDL already contains `'component'` and the
  legacy graph reads/writes it (graph.rs:3402) — DB storage is NOT
  the blocker. The real cost is a model `SymbolKind` variant plus
  its exhaustive matches (facts.rs:301) and persist mappings.
  `Function` choice stands; revisit only if a component-specific
  query appears.
- Stored changes on rescan (no DDL/fingerprint change; identity
  `(folder_id, fqn)` updates in place): `nodes.kind`
  module→function (persist.rs:614), `props.symbol_kind` flips
  (:586), `nodes.is_exported` false→true via Public (:582).

## Tests

- svelte.rs:291 pin flips `Module` → `Function` (+ `·mod` suffix
  assertion; message text updated — it currently says "still a
  module"). Verified: the ONLY pin that breaks (Vue's no-script
  test asserts FQN only; reachability Module tests use Rust
  fixtures). The `file_module` comment at svelte.rs:91 is removed
  or rewritten (acceptance grep).
- New pin: component with `<script>` exporting props/functions —
  symbols[0] is `Function`, name = file stem, visibility `Public`,
  and script symbols still present after it.
- Full indexer lib suite (placement floor unaffected: same FQN
  graph shape, kind-only change on one node per .svelte file).
