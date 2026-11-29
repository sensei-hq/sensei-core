# Tasks

Every task is test first: the failing test is its own commit, then the fix.

## 1. Worktree identity and branch

- [x] 1.1 `parse_gitlink` in `scan_logic.rs`: main checkout, linked worktree (relative and absolute gitdir),
      submodule gitlink, malformed file. Unit tests on temp repos built with real `git worktree add`.
- [x] 1.2 `process_git_folder` reads a worktree's branch from `<gitdir>/HEAD`. Test: a worktree gets its branch.
- [x] 1.3 DDL: `folders.git_common_dir`; the scan stores it.
- [x] 1.4 Watcher maps `<common>/.git/worktrees/<name>/HEAD` to its worktree (via that dir's `gitdir` file) and
      reconciles it. Extend the `branch_switch_reconcile_target` and `is_branch_switch` tests.
- [ ] 1.5 Verify live: the 9 `lanes/` worktrees report their branches and share the main checkout's common dir.

## 2. One checkout per repository store in scope

- [ ] 2.1 `folder_ids_for_workspace` returns the main checkout per store, not its worktrees. Test with one main
      checkout and two worktrees.
- [ ] 2.2 MCP sends its cwd folder; a cwd inside a worktree reads the worktree. Test both directions.
- [ ] 2.3 A name that resolves to a worktree reads the worktree.
- [ ] 2.4 Verify live: `search is_checkout` returns 1 hit from `sensei/`, and 1 from a worktree cwd.

## 3. The core

- [ ] 3.1 `choose_core_ref(store)`: unit tests for each rank in D2, including remote-over-local and the HEAD fallback.
- [ ] 3.2 DDL: `folder_kind` gains `core`; `folders.core_folder_id` (FK, `on delete set null`, partial index).
- [ ] 3.3 Core build task: extract with `git archive` into `~/.sensei/cores/<repository_id>/`, create the core folder,
      index it. Test: the repository's `git worktree list` and refs are unchanged afterwards.
- [ ] 3.4 Core move A → B: re-extract and re-index only the changed paths. Test: a file changed between A and B is
      re-indexed; an untouched one keeps its node ids.
- [ ] 3.5 Core switch when a better ref appears (develop-only repo gains `origin/main`). Test.
- [ ] 3.6 Watcher: writes to `packed-refs`, `refs/remotes/**`, `refs/heads/**` re-evaluate the core.
- [ ] 3.7 Index audit skips `kind = 'core'` in the misrooted-folders class.

## 4. Overlays

- [ ] 4.1 DDL: `sensei.overlay_removed_files (folder_id, file_path)`, primary key on both, `folder_id` cascade.
- [ ] 4.2 Overlay diff from git (D4), filtered by the scan exclusions. Unit tests per status row.
- [ ] 4.3 Scan of a checkout with a core writes overrides and removals only.
- [ ] 4.4 `checkout_view(folder_id)` resolver.
- [ ] 4.5 Two-tier call resolution from overlay code. Test: a call from an override into an untouched file resolves to
      the core node.
- [ ] 4.6 Reads through `checkout_view`: search, callers, callees, impact, symbol lookup. Per read: overridden symbol
      shows the overlay version; removed file's symbols are absent; core callers of an overridden symbol are mapped.
- [ ] 4.7 Core re-index nulls and re-resolves overlay edges into it.
- [ ] 4.8 Convert existing full copies (D8), batched per file. Test: a converted copy yields the same view.
- [ ] 4.9 Verify live: checkout node counts drop to their diffs; removing a worktree takes seconds.

## 5. Following the core and the checkout

- [ ] 5.1 Single-path re-diff on a checkout edit (hash against the core).
- [ ] 5.2 Checkout HEAD written (switch, commit, rebase) → recompute its diff as a set difference. Test: switching
      between two branches touches only the paths that differ.
- [ ] 5.3 Core move fans out a re-diff of exactly the A..B paths to every overlay in the store.
- [ ] 5.4 Verify live: switch `sensei/` from develop to main and back; no full re-index; views follow.

## 6. Ship

- [ ] 6.1 CHANGELOG, `docs/guide` indexing page, `folders` table and `folder_kind` comments.
- [ ] 6.2 Full suite, clippy, fmt; install; release.
