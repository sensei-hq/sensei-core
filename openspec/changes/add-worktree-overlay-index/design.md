# Design — worktree overlay index

## Terms

- **Base:** the main checkout of a repository, the work tree whose `.git` is the directory a worktree's
  `commondir` names. Its folder is indexed in full, exactly as today.
- **Overlay:** a linked worktree's folder. It stores only what differs from the base.
- **Override:** an overlay `files` row for a path whose content differs from the base, or that the base lacks.
- **Removal:** a row in `overlay_removed_files`: a path the base has and the worktree does not.
- **View of a folder:** for a base, its own rows. For an overlay, its overrides, plus the base's rows for every path
  it neither overrides nor removes.

## D1 — Detecting a worktree

`.git` is a file → read `gitdir: <path>` (relative paths resolve against the worktree). If `<gitdir>/commondir`
exists it is a linked worktree; the common dir is that file's content resolved against `<gitdir>`, and the base work
tree is the common dir's parent. With no `commondir` it is a submodule gitlink; it keeps today's behaviour.

One pure function, `parse_gitlink(path) -> Gitlink { Dir | Worktree { gitdir, common_dir, base_tree } | Submodule }`,
owned by `scan_logic.rs` next to `is_checkout`, so the scanner and the watcher share it.

The branch is `<gitdir>/HEAD` for a worktree and `<repo>/.git/HEAD` otherwise, through `read_git_head`. A
detached HEAD stays NULL, as today.

## D2 — Base link

`folders.base_folder_id` is set when the base work tree is itself an indexed folder. When it is not (the main
checkout is outside every watch root), the worktree has no base and is indexed in full, as today. It gains a base
the next time it is scanned after the base is indexed.

`on delete set null`: deleting a base turns its overlays into worktrees with no base, which the next scan indexes in
full. That scan is queued from the same delete.

A worktree whose base is itself a worktree cannot occur: git's `commondir` always names the main repository.

## D3 — Default scope (phase 2)

`folder_ids_for_workspace` returns base folders and folders with no base. Overlays are excluded unless named:

- The MCP server already resolves its cwd to a workspace (`crates/mcp/src/main.rs:248-278`). It will also send the cwd's
  folder (new); when that folder is an overlay, the scope is that overlay's view instead of its base.
- An explicit folder or repository name that resolves to an overlay reads that overlay's view.

In phase 2, before overlay storage exists, "an overlay's view" is simply its own full copy.

## D4 — Overlay storage (phase 3)

On scan, for each file on disk the worktree's hash is compared with the base's `files.content_hash` for that path:

| On disk in worktree | In base | Stored in overlay |
|---|---|---|
| same hash | yes | nothing |
| different hash | yes | an override (files + nodes + edges) |
| present | no | an override |
| absent | yes | a removal |

The existing per-file gate (`files` row written only after indexing, `process.rs`) applies to overrides unchanged.

Unique keys stay folder-scoped. An override's nodes and the base node they shadow have the same
`(file_path, kind, name, fqn)` in different folders, and that pairing is how reads find the shadowed node.

## D5 — Edge resolution across the boundary (phase 3)

- **From overlay code:** a call site in an override resolves against the overlay's own nodes first, then the base's
  nodes in paths that are neither overridden nor removed. The second case writes an edge with
  `folder_id = overlay` and `target_id` = a base node. This is the first cross-folder edge.
- **From base code into an overridden file:** not stored per overlay. The base edge already points at the base's
  version of the symbol. An overlay read maps it at query time: when the target's path is overridden, the edge's
  target becomes the override's node with the same identity. When the override has no such node, the edge reads as
  unresolved, which is the truth for that branch.
- **Callers in an overlay view:** edges in the overlay targeting X, plus base edges targeting X's shadowed base node
  whose source file the overlay neither overrides nor removes.
- **Base changes under an overlay edge:** re-indexing a base file nulls `target_id` on edges into its nodes before
  deleting them (`graph.rs:2020`, `:2087`). Overlay edges ride the same path, and the resolver pass re-resolves them.
  That pass gains the two-tier lookup above.

## D6 — Following the base (phase 4)

The base's watcher event for a changed path enqueues one `OverlayRediff { overlay_id, path }` per overlay on the
base. The task hashes the worktree's copy, then compares it with the base's new hash:

- equal, with an override → drop the override (delete its file row; the cascade is now cheap);
- different, with no override → index the path into the overlay;
- worktree lacks the path, base gained it → add a removal.

A base branch switch reconciles the base in full, then re-diffs every overlay on it.

## D7 — Converting existing copies

The version rescan already clears every root's gate (#544). The conversion runs when a worktree folder is scanned
with a base and is not yet marked as an overlay. It deletes the rows of every path whose hash equals the base's,
batched per file to keep each lock short, then marks the folder `props.overlay = true`. Measured cost with the
#545 indexes: ~3 minutes per 25k-node worktree, run as background tasks.

## Rejected alternatives

- **Branch-aware rows in one folder** (a `branch` column on files and nodes): every unique key and every read changes,
  and two worktrees on one branch still collide.
- **Content-addressed sharing** (nodes keyed by file hash, shared across folders): the cleanest storage, but node
  identity, parent links and edges are all per folder today. It is a rewrite of the graph, not a change to it.
- **Skip worktrees entirely:** a session in a worktree would read code from another branch, which is worse than
  duplicates.

## Risks

- **Read cost.** An overlay view is a union with an anti-join on overridden paths. Each read takes one scope
  resolver, `checkout_view(folder_id)`, that returns the overlay id, the base id and the shadowed path set, so the
  shape is written once.
- **Stale overlay** if the base's watcher misses an event. The next scan of the overlay re-diffs every path, and a
  periodic consistency check compares the overlay's on-disk hashes with its view.
