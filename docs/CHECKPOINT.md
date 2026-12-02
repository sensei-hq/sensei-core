# CHECKPOINT — develop e4bda4b5e, step3g 81c5bd97f (2026-12-01)

**Architecture layering: upward references are ZERO.** The guard
(`architecture::upward_references_only_go_down`) is now a rule, not a ratchet.
develop is at 40 (pushed, installed). Two stacked branches are not pushed yet:
- `refactor/layer-step3f` (worktree `lanes/layer-step3f`, 36 → 26):
  `tool_discovery` owns the MCP probe/discovery; the transcript task handlers
  live in `tasks::handlers::transcript`. Full gate (suite12) running.
- `refactor/layer-step3g` (worktree `lanes/layer-step3g`, on top, 26 → 0):
  tracker-discovery entry points, `tasks::index_report`, `WatchState`,
  `tasks::federation_pull`, `DriveConfig` → `relay_drivers`,
  `model::task::progress`, `adapters::metadata`, `indexer::workspace`,
  `api::handlers::{tickets,toggles}` (the `targets` module is gone),
  `dojo_client::live_session`, `watcher::root_watcher::unregister_root`,
  `relay_events` (new domain module), and `TaskContext` without `AppState`
  (tests build a state with `test_support::{state_of, make_state}`).
  Guard fix: a `#[cfg(test)] mod name;` file is test code and no longer
  truncates its declaring file (9 → 3 by measurement).
Dangling-refs ratchet 1,193. Step3g's DB tests run in its own full gate.

Next: when suite12 is green, run step3g's full gate (it contains step3f),
then fetch + merge `origin/develop` (collaborators push overnight), rerun
the guards, push develop, install. Then steps 6, 7, 8.
Also: `churn::run_git` → `git::run_text`; `unregister_root` discards a
restart error (`let _ = w.start()`, pre-existing — log it); overlay
3.4–3.9, phases 4–5; #586, #587; branch_switch swallow; #548, #550; 0.28.3.
Note: `scripts/fabrication-known-masks.tsv` line numbers are stale repo-wide
(gate keys on counts); only touched files are repointed.
Open questions: none. Repo rename / new public repo: 2026-12-02 with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
