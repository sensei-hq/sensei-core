# CHECKPOINT — develop (architecture step 8 done: model, indexer, transcript) (2026-12-02)

**Architecture layering step 8 done.** On develop, pushed; full suite green
(6,099), fmt + workspace clippy clean. Placement floor re-run 2026-12-02: Rust
100.00% calls / 99.91% refs; TS/JS 99.73 / 98.40; Svelte 98.68 / 99.43.
- `crates/model` (`sensei-model`): folder renamed from `crates/sensei-model`;
  now also holds the indexer's pure helpers (`languages`, `classifiers`,
  `fsutil`, `ir`, `types`, `net::addr`).
- Store code out of the indexer → `senseid/src/tasks/code_index/`
  (`persist`, `reconcile`, `pipeline`, `workspace`, `community`, `ef_core`,
  `libraries`). The indexer keeps `TellFile` + `placement_on_disk`.
- `crates/indexer` (`sensei-indexer`): `indexer` (crate root), `adapters`,
  `libraries`, `ts-driver`, vendored Kotlin/Swift grammars + build.rs.
  Test helpers behind the `test-support` feature.
- `crates/transcript` (`sensei-transcript`): the assistant transcript parsers
  and their fixtures, out of the model (model dropped rusqlite/ruzstd/dirs).
- Guards: `the_model_is_its_own_crate`, `the_indexer_is_its_own_crate`,
  `the_transcript_parsers_are_their_own_crate`;
  module cycles 2 → **1** (`tasks`/`watcher`); dangling refs 1,165 (unchanged).
- No-fabrication scanner treats `cfg(any(test, feature = "test-support"))` as
  test code. CI/coverage/pure-module list follow the moved crates.

Next: repo plan step 3 (make targets for local core CI + dōjō deploys); then
steps 4-5 (rename, public shell) — ask first; core/shell boundary open (relay,
metrics, assistants are still senseid modules). Before each push: fetch +
merge `origin/develop`, full suite.
Follow-ups: two Kotlin grammars share the C symbol `tree_sitter_kotlin`
(backlog; pinned by `the_daemon_reads_kotlin_with_the_vendored_grammar`);
`enrich_community_descriptions` masks a read error with `unwrap_or_default`;
`unregister_root` discards a restart error; `churn::run_git` → `git::run_text`;
transcript fixtures move with the parsers at the repo split; overlay 3.4–3.9;
#586, #587; #548, #550; 0.28.3.
Lessons: one scratch CARGO_TARGET_DIR. `git mv` stages renames — a later
`git add <file>` commit picks them up; commit moves together.
Open questions: which of relay / metrics / assistants are core (private)?
Repo rename / new public repo: with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
