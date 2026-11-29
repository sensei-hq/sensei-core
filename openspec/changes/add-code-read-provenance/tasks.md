# Tasks

Each task: the failing test first (its own commit), then the change.

## 1. Scope that reports what it served
- [ ] 1.1 `resolve_code_scope` returns `CodeScope { served, kind, branch, reason }`; it replaces `code_scope_for_checkout`
- [ ] 1.2 An unregistered checkout under a watch root → `checkout_not_discovered`, plus one queued `ScanRoot`
- [ ] 1.3 A checkout outside every watch root → `outside_watch_roots`, with the fix command
- [ ] 1.4 The MCP server sends `checkout` on named calls too

## 2. Pending set
- [ ] 2.1 `TaskQueue::pending_paths_under(prefixes)` over pending, blocked, running and backoffs (Events paths, a Full root, ProcessFile)
- [ ] 2.2 `PgStore::unparsed_files_in_scope(ids, limit) -> (count, sample)`
- [ ] 2.3 The watcher registry publishes each root's running state and its unflushed count

## 3. Envelope
- [ ] 3.1 `index_envelope` builds the scope, state, pending, stale, watcher and as_of fields
- [ ] 3.2 Staleness by `stat`, with a gone file and a failed stat both reported
- [ ] 3.3 All six code tools carry the envelope; rows carry `checkout` and `branch`
- [ ] 3.4 `found` on search, context_pack and get_symbol; `absent_is_unproven` with its hint

## 4. Read-your-writes
- [ ] 4.1 A small pending set is awaited by default (up to 1,500 ms) through the `TaskEvent` broadcast; `wait_ms` overrides it
- [ ] 4.2 A timed-out wait still reads and reports what is pending

## 5. MCP notice
- [ ] 5.1 A NOTE line above the response when the state is not complete or the scope does not match; tool descriptions mention `index`

## 6. Ship
- [ ] 6.1 File the `folders.status = indexed` while files are unparsed bug separately
- [ ] 6.2 Live: edit a file in a worktree and query at once → the fresh row; query an unindexed worktree → labelled main rows plus a NOTE
- [ ] 6.3 Docs (`docs/guide`, `docs/llms`, the site copies), both SKILL.md copies, CHANGELOG
