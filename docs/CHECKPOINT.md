# Checkpoint (current)

**Slice:** sensei-core burn-down nearly closed. #96 split: S1 target_eval + TG2 + TG3 SQL landed; #113 replica (DDL/store/handler) closed. Remaining #96 children: #114 TG4, #115 TG5, #116 TG6, #117 TG7. Plus #108, #107, #111, #84, #46-remainder.

**Done (recent):** TG2 definer fns + TG3 SQL resolve (b3132cb2); #113 replica store (2fd45131) + targets_sync handler (5716bea3, UserPlane batch + tick/resolve_now + schedule). Pins 908.

**Remain:** #108 deployment readers (DDL+store+tag fallback next; forge readers after); #114 TG4 (needs #108 deployments); #115 TG5 MCP/route; #116 TG6; #107 Linear; #111 registry (owner decision); #84 openspec (OWNER DECISION — recommend retire); #46 pilot/cost/fast-accept/surfaces.

**Next command:** #108 slice 1: sensei.deployments DDL + store upsert/list + tag-fallback reader (tests first).

**Open questions:** 1.0.0 scope call; #84 promote-vs-retire; #111 registry endpoint; #46 pilot gates need shadow run.

**Known-broken:** nothing new. fmt drift files uncommitted (indexer scan_logic/search/benches, store memory.rs) — pre-existing, left unstaged.
