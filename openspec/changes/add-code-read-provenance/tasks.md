# Tasks

Each task: the failing test first (its own commit), then the change.

## 1. Scope that reports what it served
- [x] 1.1 `resolve_code_scope` returns `CodeScope { served, kind, branch, reason }`; it replaces `code_scope_for_checkout`
- [x] 1.2 An unregistered checkout under a watch root → `checkout_not_discovered`, plus one queued `ScanRoot`
- [x] 1.3 A checkout outside every watch root → `outside_watch_roots`, with the fix command; a cwd that is gone → `cwd_unreadable`
- [x] 1.4 The MCP server sends its `cwd` (and `named`) on every code read; the daemon finds the checkout root on disk

## 2. Pending set
- [x] 2.1 `TaskQueue::pending_index_paths(prefixes)` over pending, blocked, running and backoffs (Events paths, a Full root, ProcessFile)
- [x] 2.2 `PgStore::pending_files_in_scope(ids, extra, limit) -> (count, sample)`: unparsed files united with the queue's and watcher's paths
- [x] 2.3 The watcher registry publishes each root's running state and its unflushed count

## 3. Envelope
- [x] 3.1 `index_envelope` builds the scope, state, pending, stale, watcher and as_of fields
- [x] 3.2 Staleness by `stat`, with a gone file and a failed stat both reported
- [x] 3.3 All six code tools carry the envelope; rows carry `checkout` and `branch`
- [x] 3.4 `found` on search, context_pack and get_symbol; `absent_is_unproven` with its hint

## 4. Read-your-writes
- [x] 4.1 A small pending set is awaited by default (up to 1,500 ms) through the `TaskEvent` broadcast; `wait_ms` overrides it
- [x] 4.2 A timed-out wait still reads and reports what is pending

## 5. MCP notice
- [x] 5.1 A NOTE line above the response when the state is not complete or the scope does not match; tool descriptions mention `index`

## 6. Ship
- [x] 6.1 File the `folders.status = indexed` while files are unparsed bug separately (#582)
- [x] 6.2 Live: edit a file in a worktree and query at once → the fresh row; query an unindexed worktree → labelled main rows plus a NOTE
  - Verified on the installed daemon 2026-11-29: an unregistered worktree → `match: false`, `outside_watch_roots`, the fix, served from `sensei` (develop), and the NOTE line from `sensei-mcp`; a fresh edit during a re-index → `indexing`, `absent_is_unproven`, no default wait (pending 1,750 > 50); `wait_ms: 800` → `waited_ms: 814`.
  - The drained edit-then-read case is covered by `a_read_waits_for_an_edit_to_be_indexed` (a real queue); live, the post-restart re-index (17k tasks) had not reached the lane.
- [x] 6.3 CHANGELOG, the session-start tool guidance, and the MCP tool descriptions (this tree has no `docs/guide`, `docs/llms` or site copies)

## 7. Saying where to read (D9)
- [x] 7.1 `PgStore::sibling_checkouts(ids)`: the git checkouts sharing a store with any of `ids`, with their branches
- [x] 7.2 A `branch` resolves to the one checkout that has it; none → `branch_not_checked_out`, several → `branch_ambiguous`, each with `scope.checkouts`
- [x] 7.3 Every `fix` names the remedy: pass `path`/`branch`/`workspace`, or call `use_checkout`/`use_workspace`
- [x] 7.4 `POST /api/code-scope` returns the resolved scope without a read
- [x] 7.5 MCP: `path` and `branch` on every code read; a call's location replaces the pin, the pin replaces the cwd; a `path` decides the workspace
- [x] 7.6 MCP: `use_checkout(path?, branch?)` pins (or clears) and answers with the resolved scope
- [x] 7.7 CHANGELOG, session-start guidance, tool descriptions; live: a call with `path` into another repository reads it
  - Live 2026-11-30 through `sensei-mcp` started in `sensei-hq/` (no checkout): `path` into rokkit → served `rokkit`, rows tagged `<home>/rokkit (develop)`; `branch: nope` → the branch NOTE listing the checkouts; `use_checkout` on this worktree → pinned, the next bare search reads it (`found`); a one-call `path` overrides the pin; `use_checkout` with no arguments clears it.

