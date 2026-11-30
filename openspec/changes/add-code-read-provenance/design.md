# Design: code-read provenance and freshness

## What exists today (inspected 2026-11-29, develop f83e146a0)

| Surface | What it does | Gap |
|---|---|---|
| `crates/mcp` proxy | sends `repoId` and, for code tools, `checkout` = the repo root of the cwd, but only when no workspace was named | a named call loses the checkout |
| `mcp_call_tool` (mcp.rs:107) | `code_scope_for_checkout` returns the checkout only if it is a **registered** linked worktree; otherwise the workspace | an unregistered worktree silently reads main |
| `search` / `context_pack` / `get_symbol` | return `functions`/`types`/`items`/`results` with `file_path`, `line_start` | no checkout, branch, found-ness or state |
| `get_callers` / `get_callees` / `get_impact` | `symbol.found` plus `coverage` (unresolved edges and why) | no checkout, branch or state |
| `sensei.folders` | `branch`, `status`, and now `git_common_dir` | `status = indexed` while 2,840 files still await a parse (live) |
| `sensei.files` | `mtime`, `content_hash`, `parsed_at` (null = no parse outcome yet), `skip_reason` | never compared to the disk at read time |
| `TaskQueue` (in-memory) | `pending` / `blocked` / `running` / `backoffs`, each task with a `path` and `folder_path`; `ScanRoot` carries `Scope::Events { changed, deleted }` | no "what is pending under this checkout" query |
| `RootWatcher` | a 500 ms debounce buffer per root thread | the buffer and the watcher's liveness are invisible to reads |

## D1 One envelope, one builder

Every code-graph response gains one top-level `index` block, built by a single function,
`index_envelope(&state, &served_scope, &result_files) -> serde_json::Value`. The six tool arms call it; nothing builds
the block by hand.

```json
"index": {
  "scope": {
    "asked":  "/…/lanes/x",
    "served": "/…/lanes/x",
    "branch": "feat/x",
    "kind":   "worktree",
    "match":  true,
    "reason": null
  },
  "state":   "indexing",
  "pending": { "count": 2840, "files": ["crates/a/src/lib.rs", "…"], "truncated": true },
  "stale":   [{ "file": "src/x.rs", "indexed_mtime": 1764441010569, "disk_mtime": 1764441099120 }],
  "watcher": "watching",
  "as_of":   "2026-11-29T12:50:10-06:00"
}
```

- **`kind`**: `worktree`, `checkout`, or `workspace` (several repositories).
- **`state`**, worst first:
  - `unindexed`: the served scope has no parsed files.
  - `indexing`: the pending set is not empty.
  - `stale`: some returned files changed on disk.
  - `complete`: none of the above.
- **`files`**: at most 20, sorted, folder-relative to the served checkout.
- **`as_of`**: the latest `files.indexed_at` in scope.

The existing keys (`functions`, `results`, `symbol`, `coverage`, and so on) are unchanged.

**Row provenance.** Each row gains `checkout` (the folder's root `abs_path`) and `branch`. The search queries already
join `files` to `folders` to reach `file_path`, so this costs two more columns, not another query. A workspace scope
spans several repositories, and phase 4 will mix core rows with overlay rows, so the block-level branch alone cannot
describe every row.

## D2 The scope served never silently differs

- The MCP server always sends its `cwd`, plus `named` when a workspace is named. The daemon finds the checkout
  root on disk, so a checkout no workspace knows yet is still identified. The server reports where it is; the daemon
  decides the scope.
- Scope resolution returns what it served and why. `code_scope_for_checkout` becomes
  `resolve_code_scope(workspace, checkout) -> CodeScope { served, kind, branch, reason }`.

| Situation | served | match | reason |
|---|---|---|---|
| The checkout is a registered linked worktree | the worktree | true | — |
| The checkout is the main checkout | the workspace | true | — |
| The checkout is under a watch root but not registered | the workspace | false | `checkout_not_discovered` (a scan of it is queued, see below) |
| The checkout is outside every watch root | the workspace | false | `outside_watch_roots`, fix: `sensei watch <path>` |
| A named workspace that does not hold the checkout's repository | the named workspace | true | — (it was asked for explicitly) |
| No checkout was sent (a non-MCP caller) | the workspace | true | — |
| The cwd cannot be resolved on disk (removed mid-session) | the workspace | false | `cwd_unreadable` |
| The cwd is in no checkout (a folder of several repositories) and no workspace is named | nothing | false | `no_checkout`, fix: name a workspace |

When the result is a mismatch, the daemon still returns the served scope's results, labelled. Most code is shared
between branches, so main's answer is usually useful. What made it harmful was the missing label. Returning `[]`
instead would make the agent fall back to grep for code the index holds.

`checkout_not_discovered` also enqueues a `ScanRoot` for the checkout, guarded by the existing
`has_pending_kind_path`, so the next read is served from the worktree.

## D3 The pending set: exactly what the index has not seen

The pending set is the union of three sources, deduplicated, all limited to the served scope's checkout paths:

1. **The queue.** A new method, `TaskQueue::pending_paths_under(prefixes) -> (usize, Vec<String>)`, walks `pending`,
   `blocked`, `running` and `backoffs` for the index kinds: `ScanRoot` with `Scope::Events` contributes its
   `changed` and `deleted` paths; `ScanRoot` with `Scope::Full` contributes the root itself (reported as
   `"<checkout>/**"`); `ProcessFile` contributes its `path`. The queue is in memory, so this costs one lock and one
   scan, with no I/O.
2. **The database.** Files in scope that were discovered but have no parse outcome:
   `parsed_at IS NULL AND skip_reason IS NULL`. Two queries over `folder_id = ANY($1)`: a count, then the first 20
   paths. `files_folder_id_idx` covers both.
3. **The watcher's unflushed buffer.** Each root thread publishes the size of its debounce map (an
   `Arc<AtomicUsize>` in a shared registry keyed by root). A non-zero count makes the state `indexing`. The paths stay
   in the thread, because the window is 500 ms.

`folders.status` is not consulted. It reads `indexed` while 2,840 files are unparsed, which is a separate bug, filed
on its own. The envelope derives its state from the three sources above, which are the facts.

## D4 Staleness of the rows returned

For the distinct files in the result (bounded by the tool's limit, at most about 50), `stat` each one and compare its
mtime to `files.mtime`:

- A changed mtime puts the file in `stale`.
- A file that is gone from the disk goes in `stale` with `disk_mtime: null`.
- A `stat` that fails for any other reason is logged and reported with `"error"`, never dropped.

This costs microseconds and needs no content hash: an mtime is what the scanner itself uses first.

## D5 Read-your-writes

An agent edits a file, then queries straight away. The edit is somewhere between the debounce and the queue.

- **Default.** If the pending set from D3 is non-empty and small (at most 50 paths, so not an initial index), the
  handler waits up to 1,500 ms for those paths to drain. It subscribes to the queue's `TaskEvent` broadcast; it does
  not poll. Then it reads.
- **`wait_ms` parameter.** An explicit value (capped at 10,000) overrides the default. `0` disables the wait.
- A wait that times out is not an error. The read proceeds, and the envelope reports what is still pending.

## D6 "Not found" is never bare

The rule lives in one place, the envelope builder. It applies to every tool:

- An empty result with `state` `indexing` or `unindexed` adds `"absent_is_unproven": true` and a hint: "not in the
  indexed files; N files in this checkout are not indexed yet — search the files directly before concluding it does
  not exist".
- `search`, `context_pack` and `get_symbol` gain the same `found` boolean that the three relation tools already have.

## D7 The MCP server shows it

The proxy still passes the daemon's JSON through. When the state is not `complete`, or the scope does not match, it
puts one plain line above the JSON:

```
NOTE: read lanes/x (feat/x) — index incomplete: 2840 files not indexed yet; results may be missing.
NOTE: lanes/x is not indexed; this answer is from sensei (develop). Run: sensei watch /…/lanes/x
```

A model reads the first line. A nested field is easy to skip.

## D8 How this meets core plus overlays (worktree phases 3–5)

When phase 4 serves overlay rows over core rows, `scope` gains `layers: [{checkout, branch, role: overlay|core}]`,
and each row's `branch` says which layer it came from. A file the overlay changed is never served from the core. The
pending set then covers the overlay's checkout and the core's commit. This change defines the fields now, so phase 4
adds a layer without changing the shape.

## Cost per read

- One in-memory queue scan.
- Two indexed queries for unparsed files.
- At most about 50 `stat` calls.
- An optional wait, bounded at 1.5 s by default, and only when a small pending set exists.

No new table and no new column.

## Rejected

- **Return `[]` on a mismatch.** That hides the code the index does hold and pushes every query to grep. A label
  serves the agent better.
- **Hash every returned file.** An mtime is enough to flag staleness, and hashing costs real I/O on every read.
- **Walk the whole checkout for unindexed files on each read.** That is a full scan per query. The queue and
  `parsed_at` already know.
- **Trust `folders.status`.** It is wrong live, as shown above.

## D9 Saying where to read: `path`, `branch`, `use_checkout`

The MCP server's cwd is fixed when the assistant starts it, so an agent that moves into a worktree, or over to
another repository, keeps reading from where the server started. The agent says where it works instead:

- **Per call.** Every code read takes optional `path` (any directory inside a checkout) and `branch`. A `path`
  also decides the workspace, so a call in `rokkit` reads `rokkit` while the session works on `sensei`.
- **For the session.** `use_checkout(path?, branch?)` pins them, as `use_workspace` pins a workspace. With no
  arguments it clears the pin. It answers with the scope it resolved, so a bad pin shows at once.
- **Precedence.** A call's `path` replaces the pin (its branch is not inherited: it may be another repository's);
  a call's `branch` alone replaces only the pinned branch; then the pin; then the server's cwd. An explicit
  `workspace` still wins for the workspace. Other tools take only the pinned path, to pick their workspace; their
  own arguments (a relay tool's `branch`) are untouched.
- **Branch.** The index is per checkout, so a branch is read through the checkout that has it checked out, among the
  checkouts of the repository at `path` (or of the workspace). None: `branch_not_checked_out`. Several:
  `branch_ambiguous`. Both list `scope.checkouts` (path and branch) to pick from.
- **Every fix names the remedy.** When the checkout cannot be derived or does not match, `fix` and the NOTE say to
  pass `path`/`branch`/`workspace` on the call, or call `use_checkout`/`use_workspace` once.

The daemon resolves the branch (it holds the checkouts); the MCP server only carries the location.
`POST /api/code-scope` returns the resolved scope without a read, for `use_checkout`.
