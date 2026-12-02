# CHECKPOINT — develop 648273f51, stack to step8 47e0a203d (2026-12-02)

**Architecture layering: upward refs ZERO, cycles 5 → 2, `sensei-model` crate.**
develop is at 648273f51 (upward refs 26; pushed). Stacked, not pushed:
- `refactor/layer-step3g` (worktree `lanes/layer-step3g`, 60f77cc90): upward
  refs 26 → 0; the guard is a rule. `TaskContext` carries the store, gateway,
  event channel and trackers, not `AppState` (tests: `test_support::{state_of,
  make_state}`). Full gate suite13 running.
- `refactor/layer-step3h` (`lanes/layer-step3h`, f222adc99), step 7: a
  module-cycle ratchet (5 → 2). `model::command_category`;
  `TrackerKind::capabilities` (one table; adapters report their kind's);
  `model::tracker::sprint::sprint_window`; `http::http_client`;
  `model::collective::anonymize`. Left: `adapters`/`indexer`/`libraries`
  (one crate in step 8) and `tasks`/`watcher` (both workers).
- `refactor/layer-step8-model` (`lanes/layer-step8`, 47e0a203d), step 8:
  `crates/sensei-model` = `model` + `util`, `paths`, `runs`,
  `canonical_json`; senseid re-exports them at its root. `test-support`
  feature for fixtures senseid's tests use; daemon-needing tests moved to
  `tracker/model_tests.rs`, `indexer/code_graph_tests.rs`; `SignalEvent`
  maps rows with a function (orphan rule). In `make bump` and `test-fast`.
  NOT YET RUN: its DB tests and the dangling-refs ratchet (1,193).

Next: suite13 green → push step3g. Then gate step8 (contains 3h): full
suite, watch the dangling ratchet; fetch + merge `origin/develop`; push;
install. Then step 8 continues: the indexer's store files (persist,
pipeline, reconcile, ef_core, community) move to `tasks`, then
`sensei-indexer` with `adapters`.
Follow-ups: transcript fixtures move with the parsers at the repo split
(model's muse test reads `../senseid/tests/fixtures`); `unregister_root`
discards a restart error (log it); `churn::run_git` → `git::run_text`;
overlay 3.4–3.9; #586, #587; #548, #550; 0.28.3.
Open questions: none. Repo rename / new public repo: with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
