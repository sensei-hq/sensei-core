# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92 #91 #94 #93 #98 #101 #95. #46 B1/B2/B3a/B4a/B4b landed.

**Done:** Go (#92); C++ scoped out (#91); perf budgets (#94); semantic fusion+structural (#93); fixture CI invariants (#98); D-6 validation (#101); relay drive loop core (#95 S1-S3: enums, tick/outcome/watchdog, 3 drivers, wire types, enabled-drive; gate 851).

**Remain (open sensei-core):** #46 B3b/B5/pilot; #84 openspec (OWNER DECISION — recommend retire); #96 planning/targets TG2-TG7, #97 releases/DORA, #99 planner baseline, #100 memory G-MEM, #102 doc-drift M4, #103 pattern recognisers, #104 capture contract.

**Next command:** push core; #96 scoping (TG1 exists as #48 M-8/M-9; TG2-TG7 gaps audit).

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #46 pilot gates need shadow run.

**Known-broken:** nothing new. Engine/indexer/model/store/protocol suites green at 2341d321 (targeted; full engine suite pending rerun post-S3). Pre-existing: scan_logic fmt/clippy.
