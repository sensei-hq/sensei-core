# CHECKPOINT — develop d9e0e5949 (2026-12-01)

**Architecture layering step 1 LANDED + installed** —
`senseid/src/architecture.rs` declares 72 modules' layers; guards
`every_module_has_a_declared_layer` + `upward_references_only_go_down`
(ceiling 190). relay.rs split (`pg_store/relay/`) merged; dangling-refs
ratchet 1,195. Live DB: `build_core` + #569 columns applied (diff = 0).

**Layering steps 2 + 4 LANDED + installed** — upward refs 190 → 142:
`api::util` pure helpers → `util`; file/git/scan/library helpers out of
`tasks` (`fsutil`, `git`, `indexer::scan_logic`, `libraries::local`,
`adapters::external_links`). Dangling ceiling 1,194. Full suite green.

**Also on develop:** per-lane test-template DBs (`sensei_test_<lane>`);
#569 learnings epic; toggles (#549, follow-ups: redeem UI, release-key
provisioning).

**Decided, docs only:** analysis steps 2–8 (pure crates, workers own the
store, per-language indexer crates); `docs/plan/2026-12-01-private-core-
public-shell.md` (`sensei`→`sensei-core` private; new public shell; dōjō
stays in core). Rename / new repo: ASK FIRST.

Remaining: layering steps 3, 5–7; `churn::run_git` → `git::run_text`; overlay 3.4–3.9, phases 4–5 (BuildCore
not triggered); #586, #587; branch_switch swallow; #548, #550; 0.28.3.

Next: layering step 3 — model types to L0 (`TurnIntent`, `Schedule`,
`WATCHDOG_ABANDONED`, transcript/catalogue/tracker/inbox types, `indexer::facts`).
Open questions: none.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`
(rustup 60 s timeout under full-suite load; passes alone). Repo
`sensei-hq/sensei` is PRIVATE; CI billing still blocked.
