# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92. #46 B1/B2/B3a/B4a/B4b landed.

**Done:** Go adapter additive (#92, 01db1e84): bar b1 .833 b2 .667 b4 .50 b8 0; scenarios pinned (gate 776). Scenario corpus fully owned (NO TEST = 0).

**Remain (open sensei-core):** #46 B3b/B5/pilot; #84 openspec (OWNER DECISION — recommend retire); #91 C++ decision, #93 semantic, #94 benchmarks, #95 relay, #96 planning/targets, #98 ratchets, #99 planner, #100 memory G-MEM, #101 registry hygiene, #102 doc-drift M4, #103 pattern recognisers, #104 capture contract. Sensei-side: consume core rev 01db1e84 (#92 acceptance).

**Next command:** sensei consume (bump core rev, fix Go exhaustiveness), then #94 benchmarks or #91 C++ decision.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #46 pilot gates need shadow run.

**Known-broken:** nothing new. Indexer 1061, model 584 green at 01db1e84. Pre-existing: rustfmt drift + clippy warning in scan_logic.rs (untouched).
