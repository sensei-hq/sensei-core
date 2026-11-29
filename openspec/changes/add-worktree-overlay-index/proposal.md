# Index a git worktree as an overlay on its main checkout

## Why

A linked git worktree is indexed as a second, complete copy of its repository. Measured on this machine
(2026-11-28, the `sensei` repository):

- 9 worktrees under `lanes/` each hold ~4,000 `files` rows and 42–49k `nodes` — about 400k of the 1.37M nodes in
  the database.
- By `files.content_hash` they are 92–99.97% identical to the main checkout. The most diverged
  (`lanes/relay-spec-decisions`) differs in 310 files and adds 3; `lanes/merge` differs in 1.
- Removing a worktree deletes its whole copy. Before #545's index that took ~46 minutes for 25k nodes; it is still
  ~3 minutes, mostly the `edges` cascade.

The copy also degrades reads, and a worktree loses its branch:

1. **Every read returns one hit per checkout.** `scope_folder_ids` (`crates/senseid/src/db/pg_store/folders.rs:2398`)
   resolves a workspace through `folder_ids_for_workspace` (`db/pg_store/mod.rs:1224`), which joins
   `folder_workspaces` on `repository_id`. All checkouts of one repository share that id, so `search`, `get_callers`
   and `get_callees` read all of them. Live: the function `is_checkout` exists as 9 nodes, one per checkout.
2. **A worktree has no branch.** `process_git_folder` reads `<folder>/.git/HEAD`
   (`crates/senseid/src/tasks/handlers/repo_scan.rs:889-891`, via `read_git_head` at
   `watcher/root_watcher.rs:905`). In a worktree `.git` is a FILE (`gitdir: <common>/.git/worktrees/<name>`), so the
   read fails. Live: all 9 worktrees have `folders.branch` NULL; the main checkout has `develop`.
3. **A worktree's branch switch is never seen.** The watcher reconciles on `<repo>/.git/HEAD`
   (`branch_switch_reconcile_target`, `root_watcher.rs:226`; `is_branch_switch`, `:740`). A worktree's HEAD lives
   at `<common>/.git/worktrees/<name>/HEAD`, which that shape check rejects.
4. **Nothing links a worktree to its main checkout.** `is_checkout` (`tasks/handlers/scan_logic.rs:27-30`) accepts
   a `.git` file or directory alike and never reads the gitlink. `sensei.folders` has no such column; only
   `repository_id` connects them, and two clones of one remote share that too.

The graph is folder-scoped end to end: `files` is `UNIQUE(folder_id, file_path)`, nodes are unique on
`(folder_id, …)` (`nodes_unique_identity`, `nodes_unique_fqn`), and edges carry `folder_id`. Live, all 160,919
`files` rows and 5.82M edges sit on `kind='git'` folders, and **zero edges cross folders**. An overlay is
therefore the first cross-folder edge, which is what the design has to get right.

## What Changes

Four phases, each shippable alone:

1. **Worktree identity and branch.** Parse the gitlink: a `.git` file whose `gitdir` holds a `commondir` is a
   linked worktree; anything else (a submodule's gitlink) is not. Record `folders.base_folder_id` (the main
   checkout's folder, when indexed) and the worktree's real branch from `<gitdir>/HEAD`. The watcher maps a write
   to `<common>/.git/worktrees/<name>/HEAD` back to that worktree and reconciles it.
2. **One checkout per repository by default.** A workspace scope reads each repository's main checkout only. A
   request whose cwd resolves inside a worktree reads that worktree. No storage change; duplicates disappear.
3. **Overlay storage and resolution.** A worktree stores only the files whose content differs from its base, plus
   a removal record for each base file it lacks. Its view is its own files, then the base's files for paths it
   neither overrides nor removes. Edges from overlay code resolve into the overlay first, then the base. Existing
   full copies are converted by the version rescan.
4. **Follow the base.** A base file change re-diffs that path in every worktree on the base: a now-diverged path
   gains an override, and an override that now matches the base is dropped.

## Impact

- **DDL:** `folders.base_folder_id` (FK to `folders`, `on delete set null`, indexed); new table
  `sensei.overlay_removed_files (folder_id, file_path)`.
- **Code:** `scan_logic.rs` (gitlink parsing), `repo_scan.rs` (branch, base link, overlay diff), `root_watcher.rs`
  (worktree HEAD mapping, base-change fan-out), `process.rs` (index into an overlay), `graph.rs` (two-tier edge
  resolution), `folders.rs`/`mod.rs` (scope resolution), every read that takes a scope.
- **Behavior:** a workspace query returns one result per symbol instead of one per checkout. A worktree session sees
  its own branch's code, which today it gets only by accident.
- **Data:** each worktree shrinks from ~45k nodes to roughly its diverged files' nodes; removing one deletes that.
- **Out of scope:** two separate clones of one remote stay independent (they have no shared object store to prove
  a base). Branch-aware metrics stay as they are (`folders.branch` remains a metrics seam).
