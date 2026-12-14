# Tasks: scan-derived-membership

Baselines recorded before implementation (2026-12-11): core
`cargo test -p sensei-store --lib workspaces` → 39 passed (filter also
matches tests outside workspaces_tests.rs; re-run at implementation start
and record the exact filter/count). Re-run fmt/clippy at start too.

## 1. Red: provenance, reconciliation, unlink (store + pipeline tests)

- [ ] 1.1 In `crates/store/src/pg_store/tests/workspaces_tests.rs` add
  design tests 1–7 (flip via atomic reconcile, manual-survives,
  manual-upgrade, scan-no-downgrade, unlink true/false,
  unlink-for-folder incl. unattributed folder, merge propagation).
  Seed with `create_workspace` + `create_test_repo_folder` (NOT
  `create_test_workspace_and_folder` — it pre-links a Manual row). They
  reference `WorkspaceMembershipSource`,
  `link_workspace_repository_with_source`,
  `reconcile_scan_membership_for_repository`,
  `reconcile_scan_membership_for_folder`, `unlink_workspace_repository`,
  `unlink_workspace_repository_for_folder`,
  `workspace_membership_count` — none exist. Run
  `cargo test -p sensei-store --lib workspaces` → compile failure (red).
- [ ] 1.2 Pipeline flip test in engine (mirror pipeline.rs:1772 shape):
  scan README `workspace: A` → rewrite to B → rescan → assert junction
  {B/scan} and A row persists. Run → red (A membership still present).

## 2. Green: DDL + store primitives

- [ ] 2.1 `database/ddl/table/sensei/repositories_in_workspaces.ddl`: add
  `source text not null default 'manual' check (source in ('scan','manual'))`
  + column comment. Verify: `make test-template` (rebuilds template DB via
  dbd deploy), store tests against it, `make test-db`. (`make
  test-db-apply` only self-tests the harness — not the gate for this.)
- [ ] 2.2 `folders.rs`: `WorkspaceMembershipSource` enum;
  `link_workspace_repository_with_source` (scan DO NOTHING / manual
  upsert-upgrade); `link_workspace_repository` delegates Manual;
  `link_workspace_repository_for_folder` manual upsert form (keep
  zero-row warning); atomic `reconcile_scan_membership_for_repository`
  (one tx) + folder form; both unlink primitives;
  `workspace_membership_count`. Run 1.1 green.
- [ ] 2.3 `workspaces.rs`: merge INSERT…SELECT carries `source`
  (`pr.source` in SELECT list) with manual-wins conflict
  (`ON CONFLICT (workspace_id, repository_id) DO UPDATE SET source =
  CASE WHEN EXCLUDED.source='manual' OR
  sensei.repositories_in_workspaces.source='manual' THEN 'manual' ELSE
  'scan' END`); split captures `(repository_id, source)` BEFORE its
  DELETE (pre-read or DELETE…RETURNING, same tx) and inserts them back.
  Run 1.1 test 7 (merge + split halves) green.

## 3. Green: both scan call sites reconcile

- [ ] 3.1 `pipeline.rs`: link site → `reconcile_scan_membership_for_repository`
  under the existing `(Some(rid), Some(pid))` guard; per removed workspace
  with `workspace_membership_count == 0`, `tracing::warn!`. Error →
  `out.errors`. Run 1.2 green; existing pipeline test (~1714) stays green.
- [ ] 3.2 `repo_scan.rs::process_git_folder`: replace
  `set_folder_workspace(.., "root", None)` with `set_folder_props`
  (role root, as today) + `reconcile_scan_membership_for_folder`, both
  under the preserved `repository_id.is_some()` guard; the two writes are
  independent (reconcile runs even if props fails — deliberate decoupling
  from today's short-circuit); same warn-on-empty reporting; each failure
  warns and continues.
  Correct the stale "no production caller" comment(s) the change makes
  true/false (pipeline.rs comment, folders.rs doc).

## 4. Verify and release

- [ ] 4.1 Gates: `cargo fmt --check`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `make check-ddl-comments
  check-no-fabrication check-sql-in-layer`, `cargo test -p sensei-store
  --lib` (full store suite), engine code_index tests (`cargo test -p
  sensei-engine`), `make test-db`. Zero failures.
- [ ] 4.2 Branch `fix/scan-derived-membership` (from `origin/develop` —
  local develop carries unrelated unpushed docs commits) → PR to
  `develop` → human approval → merge → on clean develop:
  `make release-core v=0.29.7`. The sensei companion
  (`workspace-repo-unlink`) pins core-v0.29.7.
- [ ] 4.3 After the core release exists, close core #14. Human approval
  before closing.
