# Proposal: scan-derived-membership

## Why

Core #14: a rescan adds a repository to the workspace its README frontmatter
declares but never removes the previous scan-derived membership, so a flipped
`workspace:` line (even transiently, during a `git checkout` window) leaves
the repo in both workspaces and strands a one-repo workspace in the list.
The junction writers only ever INSERT. Multi-workspace membership is
intended (#211 backfill, M:N by design) — but only user-added memberships
should survive a scan-derived flip; scan-derived ones must follow the
declaration.

## What Changes

- `sensei.repositories_in_workspaces` gains a `source` column (`scan` |
  `manual`, DDL in `database/ddl/table/sensei/repositories_in_workspaces.ddl`).
  Existing rows default to `manual` — their origin is unprovable, and
  auto-removal must never eat a membership we cannot prove the scan derived.
  Consequence, stated plainly: pre-existing rows never become flippable
  (a scan re-link never downgrades `manual`), so legacy strays persist
  until removed explicitly (the companion unlink primitive / sensei #36).
- Store primitives in `crates/store/src/pg_store/folders.rs`:
  - `link_workspace_repository_with_source(ws, repo, source)` — scan:
    INSERT ON CONFLICT DO NOTHING; manual: upsert upgrading `scan` →
    `manual`. `link_workspace_repository(ws, repo)` keeps its signature
    and delegates as `Manual` (its only production caller is the scan
    pipeline, which moves to the reconcile primitive below; all other
    callers are tests/fixtures). `link_workspace_repository_for_folder`
    (the `set_folder_workspace` user path) takes the manual upsert form.
  - `reconcile_scan_membership_for_repository(repo, keep_ws) -> Vec<Uuid>`
    — ONE transaction: insert the scan row, then delete this repo's other
    `scan` rows, returning removed workspace ids. Atomicity matters:
    link-then-remove as two calls can interleave across concurrent scans
    of two checkouts of one canonical repo and transiently reach zero
    memberships. Folder form
    `reconcile_scan_membership_for_folder(folder, keep_ws)` resolves the
    folder's repository first (no repository → empty vec, no-op).
  - `unlink_workspace_repository(ws, repo) -> Result<bool>` and
    `unlink_workspace_repository_for_folder(folder, ws) -> Result<bool>`:
    removal primitive paired with the link primitives (consumed by the
    sensei daemon's `DELETE /api/workspaces/{id}/repos/{repo_id}`, sensei
    #36). `bool` = a row was actually removed.
  - `workspace_membership_count(ws) -> Result<i64>` — junction COUNT, for
    the emptied-workspace report below (SQL stays in the store layer).
- Both production scan paths reconcile (the #14 bug lives in both):
  - `crates/engine/src/tasks/code_index/pipeline.rs` — link site switches
    to the atomic reconcile primitive.
  - `crates/engine/src/tasks/handlers/repo_scan.rs` `process_git_folder`
    — today calls `set_folder_workspace(.., "root", None)`, which would
    write `manual` rows on every ~300s reconcile and defeat the fix. It
    switches to a props write (`set_folder_props`, role `root`, as today)
    plus `reconcile_scan_membership_for_folder`. `set_folder_workspace`
    itself stays the Manual/user path (senseid add handler).
- Existing junction writers propagate `source` instead of minting
  `manual` by default:
  - `merge_workspaces`: carried rows keep their `source`; on conflict,
    `manual` wins over `scan` (either side manual → manual).
  - Merged-workspace split: inserted rows carry the original row's
    `source`.
- Emptied workspaces: the scan does not delete workspace rows. The
  existing `prune_empty_workspaces(60)` reaper (scan_root,
  discovery-only, 60s grace) already deletes emptied discovery
  workspaces; for promoted workspaces the scan emits a `tracing::warn!`
  naming the emptied workspace (reported, per the issue's "pruned or
  reported" — deletion of a possibly-renamed user workspace is not a
  scan's to perform; `heal_duplicate_name_workspaces` is unrelated
  same-name duplicate merging and is not reused).
- `dojo.*` registration is a separate schema with a structural
  upsert-move; out of scope, unchanged.

## Capabilities

### New Capabilities

- `workspace-membership`: how a repository's workspace memberships are
  recorded (provenance `source`), reconciled on rescan, and removed.

### Modified Capabilities

- None.

## Impact

- Affected code: core DDL (one table file), `crates/store` (folders.rs
  primitives, workspaces.rs merge/split propagation, tests),
  `crates/engine` (pipeline.rs + repo_scan.rs call sites, pipeline flip
  test).
- Companion sensei change `workspace-repo-unlink` consumes
  `unlink_workspace_repository_for_folder` after this lands and is
  released via `make release-core v=0.29.7`.
- Limitations (accepted, documented in design): two checkouts of one
  remote declaring different workspaces flap last-scan-wins; a
  transient checkout window self-heals on the next tick; pre-existing
  `manual`-defaulted rows are never auto-removed.
