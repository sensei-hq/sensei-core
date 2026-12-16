# Checkpoint (current)

**Slice:** sensei-core #28 — common B1–B9 bar for every language.

**Done:** `quality/bar.rs` (B1–B9 per language over the one corpus reader + vendored fixtures), first measured run with recorded ratchets, nightly harness in `placement-floor.yml`, `bar-report.json` committed, `capability_matrix()` reads measured rows (no hard-coded true), CLAUDE.md reachability rule now B1/B2/B8, spec status current. `make ci` green. Committed on develop, not yet pushed.

**Remaining:** core release v0.29.29 + push; sensei pin bump, rebuild/sign/restart daemon; close #28. Then #30 (builds-volume remainder), #24 (SCIP engines), #23 (full re-index, ops, last).

**Next command:** in `../sensei`, bump sensei-core pin to 0.29.30, run its tests, rebuild + codesign + `brew services restart sensei`, verify port 7744 health.

**Open:** PHP/Kotlin/Python placement and inheritance gaps ratcheted at measured values — close with adapter work (#24 programme). Builds volume 16G free after incremental purge.

**Known broken:** nothing. Known limits: B1/B2 measure the resolution ladder (parser arm); compiler-engine placement stays the placement floor's gate. PHP measures 0% through the ladder — recorded, not hidden.
