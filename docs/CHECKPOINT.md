# CHECKPOINT — develop 450d7b811, step3d 19376d397 (2026-12-01)

**Architecture layering, step 3 (per-domain model) nearly done.**
Upward refs 190 → 59 on develop (installed), 56 on `refactor/layer-step3d`
(worktree `lanes/layer-step3d`, one move + this checkpoint ahead of develop).
Dangling-refs ratchet 1,193. Full suite green on 450d7b811.

**On develop since 457dd0d3b** (each a red/green pair):
`model::analysis` (layering, doc_drift, neighbourhood, insight copy),
`model::collective::inbox`, `model::dojo` (attribution, gate, push marks),
`model::libraries`, `model::task` (schedule, watchdog prefix),
`model::tool_signals`, `model::tracker::usage`, `model::code_read`,
`model::mcp`, `git::history`, `classifiers::command_matches_preference`;
the delivery token no longer asks the tracker registry
(`dojo::delivery::pending_tickets` holds the G8 rule).
**On step3d:** `languages::rust_receiver`, `fqn::stated_return_type` — the
store (`db`) now has ZERO upward references.

Remaining (56): Model leaks — `languages`/`classifiers` → `indexer::lang`
(3), `config` → `adapters` (1), `relay` → `PgStore`/`api::events` (2);
Domain → Workers/Api (35) and Workers → Api (~15): step 5 (`TaskContext`
narrow capabilities, events to L0). Then steps 6, 7, 8.
Also: `churn::run_git` → `git::run_text`; overlay 3.4–3.9, phases 4–5;
#586, #587; branch_switch swallow; #548, #550; 0.28.3.
Note: `scripts/fabrication-known-masks.tsv` line numbers are stale repo-wide
(gate keys on counts); only touched files were repointed.

Next: full gate on step3d, then merge + push + install; then the Model
leaks (`languages` → `indexer::lang`).
Open questions: none. Rename / new public repo: ASK FIRST.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
