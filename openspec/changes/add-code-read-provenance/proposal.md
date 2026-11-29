# Code reads say which checkout they read, and what the index has not seen yet

## Why

An agent working in worktree X asks for a function that exists only in X. Today the answer can be wrong in three ways,
and the response gives the agent no way to tell:

1. **Wrong tree.** A checkout the daemon has not registered (outside every watch root, or not discovered yet) falls
   back to the workspace scope, which reads the main checkout (`code_scope_for_checkout`, folders.rs:2405). So does a
   call that names a workspace: the MCP server sends no `checkout` then. The agent gets main's code under a bare
   `file_path`.
2. **Not indexed yet.** Live on 2026-11-29, `lanes/index-fixes` has `status = indexed`, yet only 309 of its 3,149
   parseable files have a parse outcome. A search there returns `[]`. That is the same answer as "this function does
   not exist".
3. **Out of date.** A file edited after its last parse still serves its old signature and line numbers. Nothing
   compares the indexed `files.mtime` to the disk at read time. An edit followed straight away by a query always
   loses: the edit waits out the watcher's 500 ms debounce, then the task queue.

Only `get_callers`, `get_callees` and `get_impact` report `found`, and none of the six code tools report a checkout, a
branch, or indexing state.

## What Changes

- Every code-graph response (`search`, `context_pack`, `get_symbol`, `get_callers`, `get_callees`, `get_impact`)
  carries one `index` block. It holds:
  - the checkout asked for and the one served, with the served one's branch, and whether they match;
  - the index state: `complete`, `indexing`, `unindexed`, or `stale`;
  - the files in scope the index has not processed yet: a count, plus a sample;
  - which of the returned files changed on disk since they were parsed;
  - whether the watcher for that root is running.
- Every result row names its `checkout` and `branch`.
- The scope served never silently differs from the scope asked for. A mismatch is labelled with its reason and the
  fix.
- A small pending set is awaited briefly before the read (read-your-writes), and the caller can ask for a longer wait.
- The MCP server puts a one-line notice above any response whose state is not `complete`, or whose scope does not
  match.

## Impact

- Specs: `code-index` (ADDED requirements).
- Code:
  - `api/handlers/mcp.rs` and `api/handlers/query.rs`: the envelope, plus row provenance.
  - `tasks/queue.rs`: pending paths under a prefix.
  - `watcher/root_watcher.rs`: per-root watcher state and unflushed events.
  - `db/pg_store`: unparsed files in scope; scope resolution that returns what it served.
  - `crates/mcp`: always send `checkout`; render the notice.
- Builds on `add-worktree-overlay-index`. Its phases 3–5 (core plus overlays) serve rows from two layers, and this
  envelope is the place that says so.
- The response stays backward compatible: the new fields are additive, and the existing keys are unchanged.
