# CHECKPOINT — develop 262486f0d (2026-12-02)

**Architecture layering: steps 1–7 done, step 8 started.** All on develop,
pushed; full suite green on 262486f0d (senseid 4,965, sensei-model 467).
- Upward references: 190 → **0**. `architecture::upward_references_only_go_down`
  is now a rule (asserts zero). `TaskContext` carries the store (`store`,
  read via `pg()`), gateway, event channel and trackers — not `AppState`;
  tests build a state with `test_support::{state_of, make_state}`.
- Guard fix: a `#[cfg(test)] mod name;` file is test code and no longer
  truncates its declaring file.
- Step 7: `module_cycles_only_go_down` ratchet, 5 → **2**. Left:
  `adapters`/`indexer`/`libraries` (one crate in step 8) and
  `tasks`/`watcher` (both workers).
- Step 8: `crates/sensei-model` = `model` + `util`, `paths`, `runs`,
  `canonical_json`. senseid names it directly (`sensei_model::…`); the
  indexer does not follow a crate-root re-export. `test-support` feature for
  fixtures senseid's tests use; in `make bump` and `test-fast`.
- Dangling-refs ratchet 1,193 → **1,165** (per-identity note in resolve.rs).

Next: step 8 continues — the indexer's store files (`persist`, `pipeline`,
`reconcile`, `ef_core`, `community`) move to `tasks`, then
`sensei-indexer` with `adapters` and `libraries`; then `transcript`.
Before each push: fetch + merge `origin/develop`, full suite.
Follow-ups: transcript fixtures move with the parsers at the repo split
(the model's muse test reads `../senseid/tests/fixtures`); `unregister_root`
discards a restart error (log it); `churn::run_git` → `git::run_text`;
overlay 3.4–3.9; #586, #587; #548, #550; 0.28.3.
Lesson: one scratch CARGO_TARGET_DIR — three filled the disk once.
Open questions: none. Repo rename / new public repo: with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
