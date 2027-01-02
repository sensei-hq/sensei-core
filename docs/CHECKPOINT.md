# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92 #91 #94. #46 B1/B2/B3a/B4a/B4b landed.

**Done:** Go adapter (#92, core v0.29.58 consumed by sensei); C++ scoped out of 1.0 with rationale (#91); perf benches+budgets+CI (#94, 6e37e11b): cold 10.46s / incremental 6.43ms / query 124us measured, budgets ~5-8x headroom.

**Remain (open sensei-core):** #46 B3b/B5/pilot; #84 openspec (OWNER DECISION — recommend retire); #93 semantic (pgvector+HNSW+RRF), #95 relay drive loop, #96 planning/targets TG2-TG7, #98 ratchets, #99 planner, #100 memory G-MEM, #101 registry hygiene, #102 doc-drift M4, #103 pattern recognisers, #104 capture contract.

**Next command:** push core; #93 semantic scoping (read spec + embed handler state).

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #46 pilot gates need shadow run.

**Known-broken:** nothing new. Indexer 1061, model 584 green. Pre-existing: scan_logic.rs fmt drift + clippy warning (untouched); senseid store tests need live Postgres (proven baseline).
