# Checkpoint (current)

**Slice:** sensei-core #24 — SCIP engines for Java/Python/C# (next).

**Done:** #30 closed — phases 1–3 + 4.1 shipped in core v0.29.31 (tag pushed), sensei pinned (7f0113a68) + daemon rebuilt/verified. `/api/builds` live: 16 workspaces (13 linked), 36 bun packages, 13 Maven projects, 1 reclaim candidate (9.5G); warm hit 3ms via SWR cache + boot warm-up (cold walk ~4 min). Spikes: bun PASS, Maven PASS, pnpm FAIL (dangling link), Gradle unspiked, dotnet absent, .venv excluded. #28 closed earlier (common bar, capability matrix measured).

**Remaining:** #24 SCIP engines (Java/Python/C#); #23 full re-index (ops, last). Spec-only remainder: #30 task 4.2 transient-folder TTL (unticked in openspec).

**Next command:** read issue #24 (`gh issue view 24` in sensei-core) and ground scope — the bar ratchets (PHP/Python/Java gaps) name what placement must improve.

**Open:** Builds volume ~10G free — purge `debug/incremental` before large builds. Bar ratchets for B4 (~46–50% rust/ts/java/csharp) and PHP 0% ladder placement await engine work.

**Known broken:** nothing. Known limits: /api/builds first hit after boot may compute ~4 min if it beats the warm-up; node_modules/JVM linking is opt-in only (`builds_volume.link_node_modules` / `.link_jvm_target` config), default off.
