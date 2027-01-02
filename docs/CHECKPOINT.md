# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92 #91 #94 #93 #98 #101 #95. #46 B1/B2/B3a/B4a/B4b landed; #96 S1 landed (dc382d84).

**Done:** Go (#92); C++ scoped out (#91); perf budgets (#94); semantic fusion (#93); fixture invariants (#98); D-6 validation (#101); relay drive loop (#95); target_eval pure core TG3/TG4 resolution/verdict/ratchet/delta (#96 S1, gate 860).

**Remain (open sensei-core):** #96 TG2 store/readers/TG5-7/C-1/T-1/arch-metrics; #46 B3b/B5/pilot; #84 openspec (OWNER DECISION — recommend retire); #97 releases/DORA, #99 planner baseline, #100 memory G-MEM, #102 doc-drift M4, #103 pattern recognisers, #104 capture contract.

**Next command:** push done; #102/#104 audit-scoping (pick bounded slice).

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #46 pilot gates need shadow run.

**Known-broken:** nothing new. Suites green at dc382d84 (targeted). Pre-existing: scan_logic fmt/clippy.
