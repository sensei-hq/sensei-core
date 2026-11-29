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
- [ ] 6.2 Live: edit a file in a worktree and query at once → the fresh row; query an unindexed worktree → labelled main rows plus a NOTE
- [ ] 6.3 CHANGELOG, the session-start tool guidance, and the MCP tool descriptions (this tree has no `docs/guide`, `docs/llms` or site copies)
