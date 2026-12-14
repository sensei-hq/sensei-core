# Tasks: builds-volume slice 1 — read-only status (core #30)

Original full plan: sensei-hq/sensei
`openspec/changes/builds-volume/` (phases 1–5). This slice
implements phase 1's core half in sensei-core; doctor/health
surfacing follows in sensei once the report exists.

## 0. Phase 3 — scheduled reclaim (active)

- [ ] 0.1 Red: apply semantics (stale removed, cleaned cache
  recreated empty, fail-open per candidate) + keep-days parse;
  tick test (config-driven volume, missing-volume no-op).
- [ ] 0.2 `apply_reclaim` (dummy-manifest cargo clean parity)
  + `builds_reclaim` scheduler tick, spawned beside the other
  pruners in senseid.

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
