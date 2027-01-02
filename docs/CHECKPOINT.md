# Checkpoint (current)

**Slice:** sensei-core issue burn-down (goal active 2026-12-31) — #67, #81, #52 closed.

**Done:** #67 closed (pgvector CI already fixed `cf21d491`/`36a0a79b`, verified green run 53090419003). #81 pin gate landed `dc066db6` (627 pins resolve, 138 allowlisted; 133 rotten downgraded to `# gap:` #83). #52 prune landed `0425afb0`: single-owner lists in `scan_logic`, `default_prunes`/watcher/globseed derived, generic bin/obj/out with src/+checkout exemptions; `vendor/` deliberately NOT pruned (linguist-vendored contract — deviation documented in code + issue). Suites: model 577, indexer 1053, engine 2200 green. Follow-ups filed: #87 (scope-change scan-state), #88 (process_file hard-errors on pruned paths).

**Remain (open in sensei-core):** #53 guardrails (doctor footprint → thresholds → pause → memory watchdog), #49 dojo bind (strike stale Atlas scope), #46 B1–B4, #48 M8 core slice, #50 (split recommended; spec-table drift quick-fix), #81-done/#82 vacuous pins (7 allowlisted + 57 data-dependent), #83 NO TEST sweep (242 + 133 downgraded pins), #84 openspec (OWNER DECISION: promote vs retire — recommendation retire), #85 Kotlin scenarios, #86 toggles/health scenario sets, #87, #88.

**Next command:** #53 slice 1 — doctor footprint reporting (find doctor surface, TDD), or #86/#85 scenario authoring. Owner decisions queued: #84 openspec, #50 split.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #50 split approval; sensei#86 items 3+6 (scaffold move, CLI naming).

**Known-broken:** nothing new. LICENSE holder rename committed both repos (core `895657ee`, sensei `bf7ab80ad` on main — flagged earlier).
