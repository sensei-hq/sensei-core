## ADDED Requirements

### Requirement: Code reads report the scope served
Every code-graph read SHALL report the checkout asked for, the scope served, the served scope's branch, and whether
they match. When they differ, the read SHALL give the reason and SHALL NOT present the served results as the asked
checkout's. Every result row SHALL name its checkout and branch.

#### Scenario: Worktree read
- **WHEN** an agent in registered worktree `lanes/x` on `feat/x` searches
- **THEN** `index.scope.served` is `lanes/x`, its branch is `feat/x`, `match` is true, and each row names `lanes/x`

#### Scenario: Unregistered worktree
- **WHEN** an agent in a worktree the daemon has not registered searches
- **THEN** the results are the workspace's, `match` is false, the reason names the cause and its fix, and the MCP
  response starts with a NOTE line saying whose code it is

#### Scenario: Named workspace from a worktree
- **WHEN** an agent in a worktree names a workspace
- **THEN** the checkout is still reported as `asked`

#### Scenario: A cwd in no checkout, no workspace named
- **WHEN** an agent whose cwd holds several repositories but is no checkout itself searches without naming a workspace
- **THEN** `asked` is the cwd, `match` is false, the reason is `no_checkout` with a fix to name a workspace, and the
  MCP NOTE says nothing was searched

#### Scenario: A path on the call
- **WHEN** a session working in `sensei` searches with `path` inside the `rokkit` checkout
- **THEN** the read is served from `rokkit`'s checkout and workspace, for that call only

#### Scenario: A branch on the call
- **WHEN** a read names a `branch` that exactly one registered checkout of the repository has checked out
- **THEN** it is served from that checkout; when none or several have it, `match` is false, the reason is
  `branch_not_checked_out` or `branch_ambiguous`, and `scope.checkouts` lists the checkouts with their branches

#### Scenario: Pinning the checkout
- **WHEN** an agent calls `use_checkout` with a path or branch that resolves to a checkout
- **THEN** later code reads are served from it until a call passes its own `path`/`branch` or the pin is cleared;
  a branch that does not resolve is not pinned, and the answer lists the checkouts

### Requirement: Code reads report what the index has not processed
Every code-graph read SHALL report an index state (`complete`, `indexing`, `stale`, `unindexed`) derived from the
task queue, from files with no parse outcome, and from the watcher's unflushed events, with a count and a sample of
the pending files. It SHALL NOT derive the state from `folders.status`.

#### Scenario: Initial index in progress
- **WHEN** a checkout has 2,840 files with no parse outcome and a search finds nothing
- **THEN** the state is `indexing`, `pending.count` is 2840, `found` is false, and `absent_is_unproven` is true

#### Scenario: Edited file returned
- **WHEN** a returned file's mtime on disk differs from its indexed mtime
- **THEN** that file is listed in `stale`, and the state is at least `stale`

### Requirement: Read-your-writes for small changes
A code-graph read SHALL wait a bounded time for a small pending set in its scope to drain before reading, and SHALL
accept a caller-set wait. A wait that times out SHALL still return the read, with what is still pending.

#### Scenario: Edit then query
- **WHEN** an agent saves a file and searches for the new function within one second
- **THEN** the read waits for that file's parse and returns the new function with state `complete`
