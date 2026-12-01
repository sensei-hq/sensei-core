# CHECKPOINT — develop 457dd0d3b (2026-12-01)

**Architecture layering steps 1, 2, 4 and most of 3 LANDED + installed.**
`senseid/src/architecture.rs` declares every module's layer; guards
`every_module_has_a_declared_layer` + `upward_references_only_go_down`.
Upward refs 190 → 88 (ceiling 93). Dangling-refs ratchet 1,193.
Full suite green on 457dd0d3b (5,425 lib tests, fmt + clippy clean).

**Step 3 so far (per-domain model, `crate::model::*`):** `sdlc`, `tracker`,
`catalogue`, `transcript` (types, parsers, path helpers, intent types),
`code_graph` (`facts`, `fqn`; `fqn::from_stored`). Store-using halves stay
as the domain service.

**Decided, docs only:** analysis steps 5–8 (pure crates, workers own the
store, per-language indexer crates); `docs/plan/2026-12-01-private-core-
public-shell.md` (`sensei`→`sensei-core` private; new public shell; dōjō
stays in core). Rename / new repo: ASK FIRST.

Remaining step 3: analysis types (`layering::Dep`, neighbourhood,
doc_drift), dojo types, `collective::inbox`, libraries pure parts,
`Schedule` / `WATCHDOG_ABANDONED` / `variant_str`, `tracker::usage::Usage`,
`code_read::provenance`; model-layer leaks (`languages`/`classifiers` →
`indexer::lang`, `relay`, `insights`, `config` → `adapters`).
Then steps 5 (`TaskContext` narrow capabilities, ~51 refs), 6, 7, 8.
Also: `churn::run_git` → `git::run_text`; overlay 3.4–3.9, phases 4–5;
#586, #587; branch_switch swallow; #548, #550; 0.28.3.

Next: new worktree off develop, red test lowering the ceiling, move the
analysis types to `model::analysis`.
Open questions: none.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`
(rustup timeout under load). Repo `sensei-hq/sensei` is PRIVATE; CI
billing still blocked.
