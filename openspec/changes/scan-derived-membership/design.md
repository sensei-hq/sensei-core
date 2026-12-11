# Design: scan-derived-membership

## Provenance column

`source text not null default 'manual' check (source in ('scan', 'manual'))`
on `sensei.repositories_in_workspaces`, with a column comment (house
convention — every column in this table is commented; the
`check-ddl-comments` gate itself only polices prose blocks inside
CREATE TABLE). Text+CHECK over a PG enum type matches existing convention
(e.g. `mcp_servers.ddl`) and keeps the change inside the one table DDL.

Rust side: a small enum in the store crate,

```rust
pub enum WorkspaceMembershipSource { Scan, Manual }
fn as_str(&self) -> &'static str  // "scan" | "manual"
```

## Link semantics (the upsert rule)

| Existing row | Scan link | Manual link |
|---|---|---|
| none | INSERT (`scan`) | INSERT (`manual`) |
| `scan` | unchanged | **upgrade → `manual`** |
| `manual` | unchanged (never downgraded) | unchanged |

- Scan insert: `INSERT … ON CONFLICT DO NOTHING`.
- Manual insert: `INSERT … ON CONFLICT (workspace_id, repository_id)
  DO UPDATE SET source = 'manual'`.
- `link_workspace_repository(ws, repo)` keeps its signature, delegates as
  Manual. `link_workspace_repository_for_folder` (user path via
  `set_folder_workspace`) takes the manual upsert form in its existing
  INSERT…SELECT shape, keeping its zero-row warning (folder carries no
  repository).

## Atomic scan reconciliation

`reconcile_scan_membership_for_repository(repository_id, keep_workspace_id)`
runs in ONE transaction:

```sql
INSERT INTO sensei.repositories_in_workspaces (workspace_id, repository_id, source)
VALUES ($keep, $repo, 'scan') ON CONFLICT DO NOTHING;
DELETE FROM sensei.repositories_in_workspaces
WHERE repository_id = $repo AND source = 'scan' AND workspace_id <> $keep
RETURNING workspace_id;
```

Returns the removed workspace ids. One transaction because link-then-remove
as separate calls can interleave across concurrent scans (pipeline scan vs
`ProcessGitFolder` reconcile, or two checkouts of one canonical repo) and
transiently delete to zero memberships. A no-change rescan removes nothing
(the only scan row is the kept one). Folder form
`reconcile_scan_membership_for_folder(folder_id, keep_ws)` first resolves
`folders.repository_id`; no repository → `Ok(vec![])` (nothing to
reconcile, same miss-stays-a-miss posture as the folder link).

Callers run reconciliation ONLY after the workspace resolved to a concrete
keep id (pipeline: the existing `(Some(rid), Some(pid))` guard;
`workspace_id = None` resolution failure → no link, no removal that scan).

## Call sites

- `pipeline.rs` (code_index scan): replace
  `link_workspace_repository(&pid, &rid)` with
  `reconcile_scan_membership_for_repository(&rid, &pid)`. Error →
  `out.errors`, scan continues (existing posture; retried next tick).
- `repo_scan.rs::process_git_folder`: replace
  `set_folder_workspace(&folder_id, &workspace_uuid, "root", None)` with
  the same props write it performs today — `set_folder_props` with
  `{"role": "root", "label": null}` — plus
  `reconcile_scan_membership_for_folder(&folder_id, &workspace_uuid)`.
  The existing `repository_id.is_some()` guard (repo_scan.rs:804) is
  preserved around BOTH calls — an unconditional props write would stamp
  role/label on a repository-less folder where today nothing is written.
  The two writes are independent: each failure warns and continues, and
  the reconcile runs even if the props write fails (membership is the
  correctness-critical write; role/label props are cosmetic — today a
  props failure short-circuits the link inside `set_folder_workspace`,
  and this change deliberately drops that coupling).
  `set_folder_workspace` remains the Manual path for the senseid add
  handler; its doc comment claiming "no production caller" is stale and
  corrected as part of this change (repo_scan was the caller; after this
  change the claim becomes true again for the pipeline comment — verify
  wording at both sites).

## Emptied workspaces: reported; discovery ones reaped by the existing reaper

For each removed workspace id returned, the caller checks
`workspace_membership_count(ws)`; zero → `tracing::warn!` naming workspace
and repository. The scan never deletes workspace rows:
`prune_empty_workspaces(60)` (scan_root, discovery-only, 60s grace) already
reaps emptied discovery workspaces, and a promoted workspace may carry a
rename/sessions/memories. (`heal_duplicate_name_workspaces` merges
same-name discovery phantoms into a survivor — a different defect, not
reused here.)

## Merge / split propagation

- `merge_workspaces` (workspaces.rs INSERT…SELECT): carry `source` from
  the source-workspace row (`pr.source` joins the SELECT list); on
  conflict manual wins — Postgres has no `existing` alias, so:
  `ON CONFLICT (workspace_id, repository_id) DO UPDATE SET source = CASE WHEN EXCLUDED.source = 'manual' OR sensei.repositories_in_workspaces.source = 'manual' THEN 'manual' ELSE 'scan' END`.
- Merged-workspace split (workspaces.rs:920-935) DELETEs the junction
  rows BEFORE its INSERT…SELECT, so the inserted rows cannot read
  `source` back from the table. The split captures
  `(repository_id, source)` pairs BEFORE the DELETE (pre-read in the same
  transaction, or `DELETE … RETURNING repository_id, source`) and inserts
  them back with their original `source`.

## Unlink primitives

```rust
unlink_workspace_repository(ws, repo) -> Result<bool, String>
  DELETE FROM sensei.repositories_in_workspaces
  WHERE workspace_id = $1 AND repository_id = $2   -- rows_affected > 0

unlink_workspace_repository_for_folder(folder_id, ws) -> Result<bool, String>
  DELETE FROM sensei.repositories_in_workspaces
  WHERE workspace_id = $1 AND repository_id = (
    SELECT repository_id FROM sensei.folders WHERE id = $2)
```

`false` covers both "folder carries no repository" and "no such
membership" — the consumer (DELETE handler) maps both to 404. Unlink
ignores `source`: it is only called from an explicit user action.

## Limitations (accepted)

- **Two checkouts, divergent declarations**: the junction is keyed on the
  canonical repository (by remote), so two checkouts declaring different
  workspaces flap last-scan-wins. The four measured M:N repositories
  (DDL header) got there by hand/backfill — `manual` rows are protected by
  the never-downgrade rule — but pure scan-derived memberships from
  divergent checkouts are not stable. Accepted: there is no checkout
  grain in the junction to key on instead.
- **Transient checkout windows**: the seconds-long old-README window in
  #14's repro now deletes the correct scan membership during that window
  and self-heals on the next tick after the new README lands.
- **Legacy rows**: pre-column rows default `manual` and can never flip
  away (scan never downgrades). Legacy strays persist until explicit
  unlink (sensei #36) — by design; auto-removing unprovable rows is the
  worse failure.
- **Subtree inheritance**: a subtree repo inherits its parent's workspace
  by name, so a parent flip reaches it only on its own next scan.

## Tests (red first)

Store tests in `workspaces_tests.rs` (DB-backed, `pg_store()` pool).
Seeding must NOT use `create_test_workspace_and_folder` — it pre-links via
`set_folder_workspace` (a Manual row under this change) and would poison
tests 1–4. Seed with `create_workspace` + `create_test_repo_folder`
(repository-bearing; test_support.rs) and link only through the primitives
under test; test 6's no-repository folder uses
`create_test_folder_unattributed`.

1. **Flip**: reconcile_scan(repo, A); reconcile_scan(repo, B) →
   memberships == {B}; second call returns [A].
2. **Manual survives**: manual-link A; reconcile_scan(repo, B) → {A, B}.
3. **Manual upgrade**: reconcile_scan(repo, A); manual-link A;
   reconcile_scan(repo, B) → {A, B} (A's row upgraded to manual).
4. **No downgrade**: manual-link A; scan-link A (primitive); flip to B →
   {A, B}.
5. **Unlink**: link; unlink → true, row gone; unlink again → false.
6. **Unlink-for-folder**: folder with repository → true + row gone;
   unattributed folder → false, no error.
7. **Merge + split propagation**: manual row in source workspace, scan
   row for a second repo; merge → target rows keep their sources (manual
   stays manual; mixed pair conflict resolves manual-wins). Split half:
   reuse the existing split fixtures (workspaces_tests.rs:1138,1235
   shape) — a scan row and a manual row on the merged workspace split
   into the per-repo workspaces with their `source` values intact.
8. **Pipeline flip** (engine, mirrors pipeline.rs:1772 test shape): scan a
   repo whose README declares `workspace: A`; rewrite README to
   `workspace: B`; rescan; assert junction == {B} with source `scan`, and
   workspace row A still exists (reaper grace/promotion — the scan does
   not delete it).
