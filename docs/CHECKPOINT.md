# CHECKPOINT — develop 052465c4b (2026-12-01)

**Architecture layering step 1 LANDED + installed** —
`senseid/src/architecture.rs` declares 72 modules' layers; guards
`every_module_has_a_declared_layer` + `upward_references_only_go_down`
(ceiling 190). relay.rs split (`pg_store/relay/`) merged; dangling-refs
ratchet 1,195. Live DB: `build_core` + #569 columns applied (diff = 0).

**Also on develop:** per-lane test-template DBs (`sensei_test_<lane>`);
#569 learnings epic; toggles (#549, follow-ups: redeem UI, release-key
provisioning).

**Decided, docs only:** analysis steps 2–8 (pure crates, workers own the
store, per-language indexer crates); `docs/plan/2026-12-01-private-core-
public-shell.md` (`sensei`→`sensei-core` private; new public shell; dōjō
stays in core). Rename / new repo: ASK FIRST.

Remaining: layering steps 2–7; overlay 3.4–3.9, phases 4–5 (BuildCore
not triggered); #586, #587; branch_switch swallow; #548, #550; 0.28.3.

Next: `rg -n "api::util" crates/senseid/src --no-ignore -g '!target'`
(layering step 2: `api::util` → an L0 util module).
Open questions: none.

Known-broken: none. Flake: `rust_references_are_placed_by_rust_analyzer`
(rustup 60 s timeout under full-suite load; passes alone). Repo
`sensei-hq/sensei` is PRIVATE; CI billing still blocked.
