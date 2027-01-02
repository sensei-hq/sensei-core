# Checkpoint (current)

**Slice:** sensei-core issue burn-down (goal active) — closed: #67 #81 #52 #86 #85 #88 #49(core). #53 slices 1-2 landed.

**Done:** #67, #81 pin gate `dc066db6` (681 pins), #52 prune `0425afb0`, #86 sets `e4b20e15`, #85 Kotlin scenarios + spec fix, #53 s1 `54238ac3` + s2 prune execution, #88 process guard, #49 bind pinned to landed substrate (Atlas struck; splits: core #89 round-trip, sensei#145 surface).

**Remain (open in sensei-core):** #46 B1–B4 (skill-capability), #48 M8 core slice (M-7 gating), #53 slice 3 (memory watchdog core fn; wiring/surfacing sensei-side), #50 (split recommended), #82 vacuous-pin census (8 allowlisted), #83 NO TEST sweep (242 + 133 downgraded), #84 openspec (OWNER DECISION — recommend retire), #87 scope-change scan-state, #89 governance round-trip.

**Next command:** #46 B1 scoping — read spec 04-build-plan B1 + session_facet_tags schema + existing facet stage writer; implement tags writer TDD.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #50 split approval; sensei#86 items 3+6.

**Known-broken:** nothing new. LICENSE holder rename committed both repos (core `895657ee`, sensei `bf7ab80ad` on main — flagged earlier).
