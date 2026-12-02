# CHECKPOINT — develop (architecture step 8: sensei-indexer) (2026-12-02)

**Architecture layering step 8: the indexer is its own crate.** On develop,
pushed; full suite green (senseid 3,902, sensei-indexer 989, sensei-model 543;
6,098 in all), fmt + workspace clippy clean.
- `crates/model` (`sensei-model`): folder renamed from `crates/sensei-model`;
  now also holds the indexer's pure helpers (`languages`, `classifiers`,
  `fsutil`, `ir`, `types`, `net::addr`).
- Store code out of the indexer → `senseid/src/tasks/code_index/`
  (`persist`, `reconcile`, `pipeline`, `workspace`, `community`, `ef_core`,
  `libraries`). The indexer keeps `TellFile` + `placement_on_disk`.
- `crates/indexer` (`sensei-indexer`): `indexer` (crate root), `adapters`,
  `libraries`, `ts-driver`, vendored Kotlin/Swift grammars + build.rs.
  Test helpers behind the `test-support` feature.
- Guards: `the_model_is_its_own_crate`, `the_indexer_is_its_own_crate`;
  module cycles 2 → **1** (`tasks`/`watcher`); dangling refs 1,165 (unchanged).
- No-fabrication scanner treats `cfg(any(test, feature = "test-support"))` as
  test code. CI/coverage/pure-module list follow the moved crates.

Next: step 8 continues with `transcript` as a crate. Before each push:
fetch + merge `origin/develop`, full suite.
Follow-ups: two Kotlin grammars share the C symbol `tree_sitter_kotlin`
(backlog; pinned by `the_daemon_reads_kotlin_with_the_vendored_grammar`);
placement floor last measured 2026-10-13 (CI blocked) — re-run locally;
`enrich_community_descriptions` masks a read error with `unwrap_or_default`;
`unregister_root` discards a restart error; `churn::run_git` → `git::run_text`;
transcript fixtures move with the parsers at the repo split; overlay 3.4–3.9;
#586, #587; #548, #550; 0.28.3.
Lessons: one scratch CARGO_TARGET_DIR. `git mv` stages renames — a later
`git add <file>` commit picks them up; commit moves together.
Open questions: run the placement floor now? Repo rename / new public repo:
with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
