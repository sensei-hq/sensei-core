# Checkpoint (current)

**Slice:** sensei-core #23 — full re-index (ops, last).

**Done:** #24 closed — Java SCIP engine shipped in core v0.29.32 (tag pushed; note: first tag attempt pointed at the feat commit after an ENOSPC-blocked bump, repaired by moving the tag to the bump commit 6eee3236), sensei pinned (5c183e6ba), daemon rebuilt, `sensei doctor` java ready, e2e Maven compile verified. Python emitter blocked (no scip-python wheel for 3.11/3.12/3.13; Bazel monorepo source), C# blocked (no dotnet SDK) — unblocks recorded on #24. #28 + #30 closed earlier; Builds volume freed to 60G by clearing core debug artifacts (58G regenerable).

**Remaining:** #23 full re-index (ops). Carried remainders: #30 task 4.2 transient TTL (spec), Python/C# SCIP (blocked, above), bar ratchets (PHP 0% ladder, B4 ~46–50%).

**Next command:** read issue #23 (`gh issue view 23` in sensei-core), then check daemon + DB state (`sensei doctor`, index status) before any re-index.

**Open:** Builds volume fills fast (core debug 58G regrew within days) — purge `debug/incremental` or debug tree before large builds; never plain `cargo clean` in a linked repo.

**Known broken:** nothing. Known limits: Java engine is Maven-only (Gradle unspiked, never offered); Python/C# resolve through the ladder only until their emitters are unblocked.
