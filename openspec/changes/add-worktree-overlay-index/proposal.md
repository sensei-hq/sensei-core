# Index every checkout as a layer on its branch's core

## Why

A linked git worktree is indexed as a second, complete copy of its repository, and a branch switch re-indexes a
checkout in full. Measured on this machine (2026-11-28, the `sensei` repository):

- 9 worktrees under `lanes/` each hold ~4,000 `files` rows and 42–49k `nodes` — about 400k of the 1.37M nodes in
  the database.
- By `files.content_hash` they are 92–99.97% identical to the main checkout. The most diverged
  (`lanes/relay-spec-decisions`) differs in 310 files and adds 3; `lanes/merge` differs in 1.
- Removing a worktree deletes its whole copy. Before #545's index that took ~46 minutes for 25k nodes; it is still
  ~3 minutes, mostly the `edges` cascade.

Measured against the default branch (`git diff --name-only origin/main`, 4,144 tracked files), every checkout is
small: `sensei/` on develop differs in 64 files, `lanes/merge` in 0, `lanes/shellscreen` in 116,
`lanes/relay-spec-decisions` in 571.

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
4. **Nothing links checkouts that share a repository store.** `is_checkout` (`tasks/handlers/scan_logic.rs:27-30`)
   accepts a `.git` file or directory alike and never reads the gitlink. Only `repository_id` connects checkouts, and
   two separate clones of one remote share that too.

The graph is folder-scoped end to end: `files` is `UNIQUE(folder_id, file_path)`, nodes are unique on
`(folder_id, …)` (`nodes_unique_identity`, `nodes_unique_fqn`), and edges carry `folder_id`. Live, all 160,919
`files` rows and 5.82M edges sit on `kind='git'` folders, and **zero edges cross folders**. Overlays introduce the
first cross-folder edges, which is what the design has to get right.

## What Changes

One model for worktrees and branches: each repository store keeps a **core** for each active branch, `main` and
`develop`. Every checkout (the main checkout on any branch, and every linked worktree) is a **layer** on the core of
the branch it came from, storing only what differs from it.

- **Active-branch cores:** `main` (else `master`) and `develop`, remote-tracking ref first, else local. The `main`
  core is complete; the `develop` core stores only its diff from `main`. Nothing creates a branch or fetches.
- **Core tree:** each core's commit is extracted with `git archive` into `~/.sensei/cores/<repository_id>/<branch>/`,
  a folder sensei owns. When a core's commit moves, only the paths that changed between the two commits are
  re-extracted and re-indexed, and the layers above re-diff only those paths.
- **A checkout's base:** the core whose commit leaves it the smallest diff, i.e. the branch it was created from. A
  worktree created from `develop` is layered on the `develop` core and, until it changes something, queues nothing.
  Today it queues every file in the checkout.
- **Overlay diff from git:** `git diff --no-renames --name-status <base>` plus untracked files lists what a checkout
  changed. Only those files are indexed; a deleted file is recorded as a removal.
- **A branch switch** re-measures the base and recomputes the diff. It no longer re-indexes the checkout.
- **Scope:** a workspace read sees the main checkout's view (its layers down to `main`), one result per symbol. A
  request from inside a worktree sees that worktree's view.

Five phases, each shippable alone: worktree identity and branch; one checkout per repository in scope; the core;
overlays; following the core.

## Impact

- **DDL:** `folder_kind` gains `core`; `folders.core_folder_id` (FK to `folders`, `on delete set null`, indexed);
  `folders.git_common_dir`; new table `sensei.overlay_removed_files (folder_id, file_path)`.
- **Code:** `scan_logic.rs` (gitlink parsing, core ref choice), `repo_scan.rs` (branch, core link, overlay diff),
  `root_watcher.rs` (worktree HEAD, ref changes), a new core task (extract + index a commit), `process.rs` (index into
  an overlay), `graph.rs` (two-tier edge resolution), `folders.rs`/`mod.rs` (scope), every read that takes a scope,
  the index audit's misrooted-folders class (core folders live outside every watch root).
- **Disk:** one extracted tree per repository with a checkout, the size of its tracked files.
- **Behaviour:** one result per symbol instead of one per checkout; a worktree session sees its own branch's code; a
  branch switch costs its diff, not the repository.
- **Out of scope:** separate clones of one remote stay independent (no shared store to prove a common core).
  `folders.branch` stays a metrics seam.
