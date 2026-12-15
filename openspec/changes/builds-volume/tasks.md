# Tasks: builds-volume slice 1 — read-only status (core #30)

Original full plan: sensei-hq/sensei
`openspec/changes/builds-volume/` (phases 1–5). This slice
implements phase 1's core half in sensei-core; doctor/health
surfacing follows in sensei once the report exists.

## 0. Phase 3 — scheduled reclaim (active)

- [x] 0.1 Red: apply semantics (stale removed, cleaned cache
  recreated empty, fail-open per candidate) + keep-days parse;
  tick test (config-driven volume, missing-volume no-op).
- [x] 0.2 `apply_reclaim` (dummy-manifest cargo clean parity)
  + `builds_reclaim` scheduler tick, spawned beside the other
  pruners in senseid.

## 0A. Phase 2 — silent link-on-register + repair (active)

Consent resolved 2026-12-14 (bfda6378, c8b64b3f): onboarding approves
volume creation once; linking/repair then silent; opt-out is the
existing watch-root exclusion configuration.

- [x] 0A.1 Red: link semantics (real target moves + symlink +
  CACHEDIR.TAG; no-target workspace links directly; existing
  non-empty volume folder set aside `.stale-<ts>` on repair;
  tracked/other-link/excluded untouched; failed move leaves local
  target) + `link_candidates` filter (exclusions, volume-internal).
- [x] 0A.2 `apply_link`/`link_candidates` in `builds_volume.rs`
  (script parity with `link-build-dir`) + `builds_link` scheduler
  tick (config root, missing-volume no-op, fail-closed exclusions
  per root), spawned beside `builds_reclaim` in senseid; schedule
  rows seeded for both builds ticks.

## 0B. Setup step in install/configure (CLI first, app wizard after)

User decision 2026-12-14: CLI first (`sensei doctor` section reports
status; `--fix` runs the approved creation in-terminal), no reserve
size (pool-shared like the script's volume). Primitives live in
`sensei-foundation` (the CLI's existing host-probe crate); the app
wizard step follows once a daemon status endpoint exists (phase 4).

- [x] 0B.1 Red: `diskutil info /` parsing (container + free bytes),
  `addVolume` argv, volume-name extraction, exists check.
- [x] 0B.2 `build_volume` foundation module + doctor builds section
  (ready/missing, approved creation with confirm, named refusal).

## 1. Red tests first

- [x] 1.1 `folder_name` mirrors link-build-dir (inside and
  outside the name root).
- [x] 1.2 Workspace status: linked / other-link / tracked /
  unlinked-with-size / unlinked-missing.
- [x] 1.3 Discovery finds Cargo.lock workspaces, pruning
  target/, node_modules/, fixtures/.
- [x] 1.4 Reclaim dry-run: idle stale copy is a candidate;
  recent cache, nested cache, and git-tracked cache are not.

## 2. Implement (crates/engine/src/builds_volume.rs)

- [x] 2.1 Discovery + per-workspace status with sizes
  (symlink-aware walk, no following).
- [x] 2.2 Reclaim candidates mirroring reclaim-space's cargo
  section (CACHEDIR.TAG mentioning cargo, keep-days recency
  at depth ≤ 2, tracked/nested skips).

## 3. Verify + close slice

- [x] 3.1 builds_volume tests, clippy -D warnings, fmt clean;
  affected engine suites green.
- [x] 3.2 Commit slice on develop; note doctor surfacing as
  the sensei follow-up on core #30.
