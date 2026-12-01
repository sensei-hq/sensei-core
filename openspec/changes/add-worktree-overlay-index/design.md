# Design — core + overlay index

## Terms

- **Repository store:** one git common dir (`git rev-parse --git-common-dir`). The main checkout and all its linked
  worktrees share one.
- **Active branch:** a long-lived branch sensei keeps indexed for a store: `main` (or `master`) and `develop`.
- **Core:** the index of one active branch's commit, held in a `kind='core'` folder. A store has one core per active
  branch it has.
- **Layer:** a folder that stores only what differs from the layer below it. The bottom core (`main`) is complete;
  the `develop` core is a layer on it; every checkout is a layer on its base core.
- **Base:** the core a checkout is layered on: the active branch it was created from (D2).
- **Override:** a layer's `files` row for a path whose content differs from the layer below, or that it lacks.
- **Removal:** an `overlay_removed_files` row: a path the layer below has and this layer does not.
- **View of a checkout:** its layers top-down (checkout, base core, the core under that); each path is served by the
  topmost layer that overrides or removes it.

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

## D2 — Active branches, cores and a checkout's base

**Active branches.** A store's active branches are `main` (else `master`) and `develop`, each resolved to
`refs/remotes/origin/<name>` when present, else `refs/heads/<name>`. A remote-tracking ref is preferred: it is the
shared trunk and only moves on a fetch. A store with neither gets one core from the main checkout's HEAD commit.
Sensei never creates a branch, a ref or a worktree in the user's repository, and never fetches.

**Cores are layered.** The `main` core is complete. The `develop` core is a layer on it: its overrides and removals
are `git diff --no-renames --name-status <main_commit> <develop_commit>` (64 files in `sensei` today). A store with
only one of the two has one complete core.

**A checkout's base** is the active branch it was created from. Git does not record that, so it is measured: the core
whose commit leaves the checkout the smallest diff (`git diff --name-only <core_commit>` plus untracked files), ties
to `develop`. A worktree created from `develop` measures closest to `develop` and is layered on the `develop` core;
its overlay is only its own changes. The base is re-measured when the checkout's HEAD is written (D6), so a checkout
that switches from `develop` to `main` moves to the `main` core.

The cores are recomputed on every scan of a checkout in the store, and when the watcher sees a write to
`<common>/packed-refs`, `<common>/refs/remotes/**` or `<common>/refs/heads/**`. Each core folder records its branch in
`branch` and its commit in `props.core_commit`.

## D3 — The core folder

- `kind = 'core'`, `abs_path = ~/.sensei/cores/<repository_id>/<branch>/` (a real directory sensei owns),
  `repository_id` and `root_id` copied from the main checkout, `git_common_dir` = the store.
- The tree is `git archive <commit> | tar -x` into that directory: read-only on the repository, no worktree
  registered, no index lock taken.
- It is indexed with the normal pipeline, so compile-graded languages (the compile task in `repo_scan.rs`) see a whole
  tree.
- The `develop` core extracts its whole tree (a compiler needs one; `git archive` is cheap) but indexes only its
  overrides, the paths that differ from `main`; the rest of its view is the `main` core's rows. Building it costs
  its diff from `main`, not a full index.
- **Moving a core** from commit A to B (a fetch): `git diff --no-renames --name-status A B`; extract only the added
  and modified paths (`git archive B -- <paths>`), delete removed ones, and re-index those paths. Then every layer
  above it re-diffs exactly those paths (D6).
- The core directory is not watched; only sensei writes it.
- The index audit's misrooted-folders check skips `kind = 'core'`, whose path is outside every watch root by design.

`folders.core_folder_id` on each layer points at the layer below it: a checkout at its base core, the `develop` core at
the `main` core. `on delete set null`; deleting a core queues a rebuild of it.

## D4 — Overlay storage

The overlay's change list comes from git, run in the checkout:

- `git diff --no-renames --name-status <base_commit>` — tracked files, committed or not, against its base core;
- `git ls-files --others --exclude-standard` — untracked files the indexer would also pick up.

| Status | Stored in overlay |
|---|---|
| `M`, `A`, untracked | an override (files + nodes + edges) |
| `D` | a removal |
| not listed | nothing; the layers below serve it |

Paths the indexer ignores anyway (exclusions, `scan_logic.rs:32`) are filtered out as today. The per-file gate
(`files` row written only after indexing, `process.rs`) applies to overrides unchanged.

Between scans, a watcher event on one path re-diffs that path alone by hashing it against the base view's
`files.content_hash` for that path, without running git.

**A new worktree indexes only its diff.** Its base is measured (D2), its overlay is git's list against that base, and
only those files are queued: a worktree created from `develop` with no changes queues nothing. Today it queues every
file of the checkout.

In D4 and D5, "the core" means the layer directly below. Unique keys stay folder-scoped. An override's node and
the node it shadows share `(file_path, kind, name, fqn)` in different
folders; that pairing is how reads find the shadowed node.

## D5 — Edge resolution across the boundary

- **From overlay code:** a call site in an override resolves down the layers: the overlay's own nodes first, then each
  layer below in paths no layer above it overrides or removes. A hit below writes an edge with `folder_id = overlay`
  and `target_id` = that layer's node.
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
| Branch switch / commit / rebase in a checkout (its HEAD written) | re-measure its base; recompute its diff; add, drop or replace overrides and removals |
| A core moves A → B (fetch) | re-index the A..B paths in that core; every layer above it re-diffs exactly those paths |
| New worktree appears | measure its base; create its folder as a layer on it; index only its diff |
| Worktree removed | delete its folder: its overrides only |

Recomputing a diff is a set difference between the stored overrides/removals and git's list, so an unchanged file
costs nothing.

## D7 — Scope

- `folder_ids_for_workspace` returns, per repository store, the **main checkout's view**: its layers down to the
  `main` core. Worktrees are excluded unless named.
- The MCP server already resolves its cwd to a workspace (`crates/mcp/src/main.rs:248-278`). It will also send the
  cwd's folder (new); a cwd inside a worktree reads that worktree's view.
- An explicit folder or repository name that resolves to a worktree reads that worktree's view.
- Before overlays exist (phase 2), a view is simply the checkout's own full copy.

Each read takes one resolver, `checkout_view(folder_id) -> [folder_id]`, the layers top-down. Every read picks, per
path, the topmost layer that overrides or removes it (`DISTINCT ON (file_path) … ORDER BY layer_rank`), so the rule is
written once and does not care how many layers there are.

## D8 — Converting existing copies

The version rescan clears every root's gate (#544). A checkout scanned with a core and not yet an overlay deletes the
rows of every path git does not list as changed, batched per file to keep each lock short, then sets
`props.overlay = true`. Cost with the #545 indexes: ~3 minutes per 25k-node checkout, run as background tasks. The
core is built before any checkout in its store converts.

## Rejected alternatives

- **One core per store, chosen by rank** (this change's second draft): a worktree created from `develop` was layered
  on `main` and carried the whole `develop`..`main` diff (64 files) in every such worktree, and a fetch that created
  `origin/main` switched every checkout's base at once.
- **The main checkout's working tree as the core** (this change's first draft): a branch switch there re-indexed the
  core in full and moved every worktree's base with it, so branches and worktrees behaved differently.
- **A sensei-owned detached worktree for the core:** shows in the user's `git worktree list` and takes the
  repository's locks. `git archive` reads objects only.
- **Branch-aware rows in one folder** (a `branch` column on files and nodes): every unique key and read changes, and
  two worktrees on one branch still collide.
- **Content-addressed sharing** (nodes keyed by file hash): the cleanest storage, but node identity, parent links and
  edges are per folder today. It is a rewrite of the graph.

## Risks

- **Disk:** the `main` core's extracted tree, the size of its tracked files (`sensei`: 4,144 files), plus the
  `develop` core's overrides.
- **Far-diverged branches** carry large overlays; still no larger than today's full copy.
- **Stale overlay** if the watcher misses an event: the next scan of the checkout recomputes its diff from git.
- **The first fetch of `origin/main`** in a develop-only store makes `main` the bottom core: the `develop` core
  becomes a layer on it (its diff from `main`), and checkouts keep their measured base.
