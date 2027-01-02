# Checkpoint (current)

**Slice:** sensei-core burn-down — closed: #67 #81 #52 #86 #85 #88 #49 #53 #48 #50 #87 #89 #82 #90 #83 #92 #91 #94 #93 #98 #101 #95 #104 #102 #99 #100 #97 #103 #106 #105 #112 #109 #110. #46 B1-B5 core+wiring landed (pilot/cost/fast-accept/surfaces remain). #96 S1 target_eval + TG2 store + TG3 SQL resolve landed. Children: #107 Linear, #108 deploy readers, #111 registry.

**Done:** Go (#92); C++ out (#91); perf (#94); fusion (#93); fixtures (#98); D-6 (#101); relay (#95); target_eval (#96 S1); capture (#104); M4 (#102); planner+baseline (#99); memory guards (#100); DORA core (#97); recognisers (#103); DoD (#106); baseline_ftr (#105); pattern_choices (#112); incidents+gate (#109); library patterns (#110); B3b+B5+B4 wiring (#46); TG2 definer fns + TG3 SQL resolve with SQL tests (#96, gate 908).

**Remain (open sensei-core):** #96 daemon replica/TG4/TG5/TG6/TG7; #46 pilot/cost/fast-accept/surfaces; #84 openspec (OWNER DECISION — recommend retire); #107 #108 #111 + new #96 children.

**Next command:** file #96 children (replica, TG4, TG5, TG6, TG7); then daemon replica DDL+store slice.

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #111 registry endpoint; #46 pilot gates need shadow run.

**Known-broken:** nothing new. SQL suites green on scratch dojo deploy at b3132cb2.
