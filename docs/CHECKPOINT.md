# CHECKPOINT — develop e4bda4b5e, step3f d4417425d (2026-12-01)

**Architecture layering, step 3 done; step 5 under way.**
Upward refs 190 → 40 on develop (pushed, installed), 36 on
`refactor/layer-step3f` (worktree `lanes/layer-step3f`).
Dangling-refs ratchet 1,193. Full suite green on e4bda4b5e (5,427 tests).

**On develop since eba4030f9:** `model::code_graph::adapters` (language
descriptors; `LanguageAdapter::descriptor`), `adapters::manifest::members`
(the `config` module is gone), `model::events`, `model::collective::generalise`.
**On step3f:** `tool_discovery::{mcp_discovery, mcp_probe}` (from `tasks`).

Remaining (36): Model → DataAccess 1 (`relay/rows.rs` → `PgStore`);
Domain → Workers 20, Domain → Api 6, Workers → Api 9. Clusters:
`transcript/mod.rs` worker entry points (`run_backfill`, `run_finalize_wave`,
`run_ingest_capture`, `backfill`, `dispatch`, `sync_transcript_watches`) →
`tasks/handlers`; `tracker/discover`, `code_read` → `TaskQueue`/watcher;
`indexer/pipeline` → `repo_scan`/`progress`; `federation` → `ticker`;
`targets/http`, `toggles`, `dojo/client`, `tasks/executor`, `tasks/dojo_sync`
→ `api`. Then steps 6, 7, 8.
Also: `churn::run_git` → `git::run_text`; overlay 3.4–3.9, phases 4–5;
#586, #587; branch_switch swallow; #548, #550; 0.28.3.
Note: `scripts/fabrication-known-masks.tsv` line numbers are stale repo-wide
(gate keys on counts); only touched files are repointed.

Next: move the `transcript` worker entry points into `tasks/handlers`
(red ceiling first), then the full gate on step3f, fetch + merge
`origin/develop` (collaborators push overnight), push, install.
Open questions: none. Repo rename / new public repo: 2026-12-02 with the user.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`.
Repo `sensei-hq/sensei` is PRIVATE; CI billing still blocked.
