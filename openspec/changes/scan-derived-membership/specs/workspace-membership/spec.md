# workspace-membership

How a repository's workspace memberships are recorded, reconciled on
rescan, and removed. Membership lives in
`sensei.repositories_in_workspaces`; every row carries a provenance
`source` (`scan` or `manual`).

## Provenance

**WHEN** the scan links a repository to its resolved workspace, **THEN** the
junction row's `source` is `scan`. **WHEN** a user assigns a folder to a
workspace (`set_folder_workspace`), **THEN** the row's `source` is
`manual`. Rows that predate the column default to `manual`.

## Link conflicts

**WHEN** a manual link targets a pair that already has a `scan` row, **THEN**
the row's `source` becomes `manual` (upgrade). **WHEN** a scan link targets
a pair that already has a `manual` row, **THEN** the row is unchanged
(never downgraded).

## Rescan reconciliation

**WHEN** a repository's scan-derived workspace changes (frontmatter
`workspace:` A → B), **THEN** on that rescan the previous scan-derived
membership is removed atomically with the new link, and — provided the
repository's checkouts declare a single workspace — it remains only in B
(plus any `manual` memberships). The same reconciliation applies when the
keep workspace was inherited from a parent repository (subtree): the
subtree repository reconciles on its own next scan, through the identical
path — no separate subtree test (scoped to the existing
`resolve_workspace` inheritance behavior). Reconciliation runs only after
the scan resolved a concrete workspace; a failed resolution removes
nothing that scan. **WHEN** the removal empties a workspace, **THEN** a
discovery workspace with no sessions, recommendations, or memories is
deleted by the existing `prune_empty_workspaces` reaper within its grace
period (subject to the reaper's existing guards), and any emptied
workspace is named in a scan warning log; the scan itself never deletes
the workspace row.

## Manual membership survives

**WHEN** a membership was added by hand (or upgraded to `manual` by a later
hand assignment) and the scan-derived workspace flips, **THEN** the manual
membership is untouched by the reconciliation. Pre-column rows default to
`manual` and are therefore never auto-removed.

## Merge and split carry provenance

**WHEN** workspaces merge, **THEN** carried memberships keep their
`source`, and a pair present on both sides resolves to `manual` if either
side was `manual`. **WHEN** a merged workspace splits, **THEN** inserted
memberships carry the original row's `source`.

## Unlink

**WHEN** `unlink_workspace_repository` is called for an existing
`(workspace, repository)` pair, **THEN** the row is deleted and the result
is `true`; for a pair with no row, the result is `false` and nothing
changes. The folder form resolves the folder's repository the same way the
link form does; a folder carrying no repository unlinks nothing (`false`).
