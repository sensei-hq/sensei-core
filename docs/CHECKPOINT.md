# Checkpoint (current)

**Slice:** sensei-core burn-down nearly closed. #96 children done: #113 (replica), #114 (TG4 core). Remaining open sensei-core: #115 TG5, #116 TG6, #117 TG7, #107 Linear, #111 registry, #84 openspec, #46 remainder.

**Done (recent):** TG2/TG3 SQL (b3132cb2); #113 replica+handler (2fd45131, 5716bea3); #108 deployments+readers (a85650b1, e785527f); #114 TG4 DDL (36a46acf) + store/readers/push (07914ac3, mutation probes killed). Pins 908.

**Remain:** #115 TG5 projection/MCP core + dojo resolve route; #116 TG6 accept-miss; #117 TG7 surfaces (sensei); #107 Linear adapter; #111 registry (owner endpoint decision); #84 openspec (OWNER DECISION — recommend retire); #46 pilot gates/cost/fast-accept/surfaces.

**Next command:** #115 core slice: planner projection + get_targets/get_ticket pure logic + tests (planner.feature gap).

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #111 registry endpoint; #46 pilot gates need shadow run.

**Known-broken:** nothing new. fmt drift files uncommitted (indexer, store memory.rs) — pre-existing, unstaged.
