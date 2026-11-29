# Design — core + overlay index

## Terms

- **Repository store:** one git common dir (`git rev-parse --git-common-dir`). The main checkout and all its linked
  worktrees share one.
- **Core:** the index of one commit of the store's trunk branch, held in a `kind='core'` folder.
- **Overlay:** a checkout's folder (main checkout or worktree). It stores only what differs from the core.
- **Override:** an overlay `files` row for a path whose content differs from the core, or that the core lacks.
- **Removal:** an `overlay_removed_files` row: a path the core has and the checkout does not.
- **View of a checkout:** its overrides, plus the core's rows for every path it neither overrides nor removes.

## D1 — Detecting a worktree

`.git` is a file → read `gitdir: <path>` (relative paths resolve against the checkout). If `<gitdir>/commondir`
exists it is a linked worktree; the common dir is that file's content resolved against `<gitdir>`. With no
`commondir` it is a submodule gitlink and keeps today's behaviour. A `.git` directory is a main checkout whose common
dir is that directory.

One pure function, `parse_gitlink(path) -> Gitlink { Main { common_dir } | Worktree { gitdir, common_dir } |
Submodule }`, owned by `scan_logic.rs` beside `is_checkout`, shared by the scanner and the watcher. The scan stores
`folders.git_common_dir`.

The branch is read through `read_git_head` from `<gitdir>/HEAD` for a worktree and `<repo>/.git/HEAD` otherwise. A
detached HEAD stays NULL, as today.

## D2 — Choosing the core branch

Evaluated against the store's refs, first match wins:

1. the target of `refs/remotes/origin/HEAD`;
2. `refs/remotes/origin/main`, then `refs/heads/main`;
3. `refs/remotes/origin/master`, then `refs/heads/master`;
4. `refs/remotes/origin/develop`, then `refs/heads/develop`;
5. the main checkout's HEAD commit.

A remote-tracking ref is preferred over the local branch of the same name: it is the shared trunk, and it only moves
on a fetch. Sensei never creates a branch, a ref or a worktree in the user's repository, and never fetches.

The choice is recomputed on every scan of a checkout in the store, and when the watcher sees a write to
`<common>/packed-refs`, `<common>/refs/remotes/**` or `<common>/refs/heads/**`. A better-ranked ref appearing (a
fetch creates `origin/main` where only `develop` existed) switches the core to it. The core folder records the chosen
ref in `branch` and the commit in `props.core_commit`.

## D3 — The core folder

- `kind = 'core'`, `abs_path = ~/.sensei/cores/<repository_id>/` (a real directory sensei owns), `repository_id` and
  `root_id` copied from the main checkout, `git_common_dir` = the store.
- The tree is `git archive <commit> | tar -x` into that directory: read-only on the repository, no worktree
  registered, no index lock taken.
- It is indexed with the normal pipeline, so compile-graded languages (the compile task in `repo_scan.rs`) see a whole
  tree.
- **Moving the core** from commit A to B (new fetch, or a better ref): `git diff --no-renames --name-status A B`;
  extract only the added and modified paths (`git archive B -- <paths>`), delete removed ones, and re-index those
  paths. Then every overlay in the store recomputes its diff (D6).
- The core directory is not watched; only sensei writes it.
- The index audit's misrooted-folders check skips `kind = 'core'`, whose path is outside every watch root by design.

`folders.core_folder_id` on each checkout points at its store's core. `on delete set null`; deleting a core queues a
rebuild of it.

## D4 — Overlay storage

The overlay's change list comes from git, run in the checkout:

- `git diff --no-renames --name-status <core_commit>` — tracked files, committed or not, against the core;
- `git ls-files --others --exclude-standard` — untracked files the indexer would also pick up.

| Status | Stored in overlay |
|---|---|
| `M`, `A`, untracked | an override (files + nodes + edges) |
| `D` | a removal |
| not listed | nothing; the core's rows serve it |

Paths the indexer ignores anyway (exclusions, `scan_logic.rs:32`) are filtered out as today. The per-file gate
(`files` row written only after indexing, `process.rs`) applies to overrides unchanged.

Between scans, a watcher event on one path re-diffs that path alone by hashing it against the core's
`files.content_hash` for that path, without running git.

Unique keys stay folder-scoped. An override's node and the core node it shadows share `(file_path, kind, name, fqn)`
in different folders; that pairing is how reads find the shadowed node.

## D5 — Edge resolution across the boundary

- **From overlay code:** a call site in an override resolves against the overlay's own nodes first, then the core's
  nodes in paths the overlay neither overrides nor removes. The second case writes an edge with
  `folder_id = overlay` and `target_id` = a core node.
- **From core code into an overridden file:** not stored per overlay. The core edge points at the core's version. An
  overlay read maps it at query time: when the target's path is overridden, the target becomes the override's node
  with the same identity; when the override has no such node, the edge reads as unresolved, which is true for that
  branch.
- **Callers in a view:** overlay edges targeting X, plus core edges targeting X's shadowed core node whose source file
  the overlay neither overrides nor removes.
- **Core changes under an overlay edge:** re-indexing a core file nulls `target_id` on edges into its nodes before
  deleting them (`graph.rs:2020`, `:2087`). Overlay edges ride the same path; the resolver pass gains the two-tier
  lookup and re-resolves them.

## D6 — Following the core and the checkout

| Event | Work |
|---|---|
| Edit in a checkout | re-diff that path against the core (hash compare) |
| Branch switch / commit / rebase in a checkout (its HEAD written) | recompute the checkout's diff; add, drop or replace overrides and removals |
| Core moves A → B | re-index the A..B paths in the core; for every overlay, re-diff exactly those paths |
| New worktree appears | create its folder as an overlay; compute its diff |
| Worktree removed | delete its folder: its overrides only |

Recomputing a diff is a set difference between the stored overrides/removals and git's list, so an unchanged file
costs nothing.

## D7 — Scope

- `folder_ids_for_workspace` returns, per repository store, the **main checkout's view**: the core plus the main
  checkout's overlay. Worktrees are excluded unless named.
- The MCP server already resolves its cwd to a workspace (`crates/mcp/src/main.rs:248-278`). It will also send the
  cwd's folder (new); a cwd inside a worktree reads that worktree's view.
- An explicit folder or repository name that resolves to a worktree reads that worktree's view.
- Before overlays exist (phase 2), a view is simply the checkout's own full copy.

Each read takes one resolver, `checkout_view(folder_id) -> { overlay_id, core_id, shadowed_paths }`, so the union and
the anti-join on shadowed paths are written once.

## D8 — Converting existing copies

The version rescan clears every root's gate (#544). A checkout scanned with a core and not yet an overlay deletes the
rows of every path git does not list as changed, batched per file to keep each lock short, then sets
`props.overlay = true`. Cost with the #545 indexes: ~3 minutes per 25k-node checkout, run as background tasks. The
core is built before any checkout in its store converts.

## Rejected alternatives

- **The main checkout's working tree as the core** (this change's first draft): a branch switch there re-indexed the
  core in full and moved every worktree's base with it, so branches and worktrees behaved differently.
- **A sensei-owned detached worktree for the core:** shows in the user's `git worktree list` and takes the
  repository's locks. `git archive` reads objects only.
- **Branch-aware rows in one folder** (a `branch` column on files and nodes): every unique key and read changes, and
  two worktrees on one branch still collide.
- **Content-addressed sharing** (nodes keyed by file hash): the cleanest storage, but node identity, parent links and
  edges are per folder today. It is a rewrite of the graph.

## Risks

- **Disk:** one extracted tree per store, the size of its tracked files (`sensei`: 4,144 files).
- **Far-diverged branches** carry large overlays; still no larger than today's full copy.
- **Stale overlay** if the watcher misses an event: the next scan of the checkout recomputes its diff from git.
- **A core switch** (e.g. `develop` → `main` after the first fetch) re-indexes the paths between the two commits and
  re-diffs every overlay; bounded by how far apart the branches are (64 files here).
