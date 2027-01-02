# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92 #91 #94 #93 #98 #101. #46 B1/B2/B3a/B4a/B4b landed; #95 S1 landed (7b479bac).

**Done:** Go (#92, core v0.29.58); C++ scoped out (#91); perf budgets (#94); semantic fusion+structural (#93, core v0.29.59 consumed by sensei); fixture CI invariants (#98); D-6 registry validation (#101); relay S1: enums + drive core + watchdog recovery (gate 805).

**Remain (open sensei-core):** #95 S2 drivers + S3 wire/enabled-drive; #46 B3b/B5/pilot; #84 openspec (OWNER DECISION — recommend retire); #96 planning/targets TG2-TG7, #97 releases/DORA, #99 planner baseline, #100 memory G-MEM, #102 doc-drift M4, #103 pattern recognisers, #104 capture contract.

**Next command:** push core; #95 S2 — read relay-drivers.feature + spec/screen/relay-*.md, build drivers.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #46 pilot gates need shadow run.

**Known-broken:** nothing new. Engine 2245+, indexer 1061, model 584, store 674+1 green at 7b479bac (store full suite pending S1 rerun — targeted green). Pre-existing: scan_logic fmt/clippy; senseid DB tests need Postgres.
