# Checkpoint (current)

**Slice:** sensei-core #28 — common B1–B9 bar for every language.

**Done:** #28 shipped and closed — core v0.29.30 (tag core-v0.29.30, pushed), sensei pinned + pushed (8761251aa), daemon rebuilt/codesigned/restarted, live `get_workspace_summary` verified measured capabilities. `quality/bar.rs` B1–B9 per language + fixtures, ratchets at first measured values, nightly harness + freshness gate, `capability_matrix()` measured, CLAUDE.md rule now B1/B2/B8. `make ci` green (incl. new `cargo check --workspace` step that caught the cfg-gated `quality` break).

**Remaining:** #30 (builds-volume remainder), #24 (SCIP engines for Java/Python/C#), #23 (full re-index, ops, last) — order by user choice.

**Next command:** read issue #30 (`gh issue view 30` in sensei-core) and ground its scope before coding.

**Open:** PHP/Kotlin/Python placement and inheritance gaps ratcheted at measured values — close with adapter work (#24 programme). Builds volume 16G free after incremental purge.

**Known broken:** nothing. Known limits: B1/B2 measure the resolution ladder (parser arm); compiler-engine placement stays the placement floor's gate. PHP measures 0% through the ladder — recorded, not hidden.
