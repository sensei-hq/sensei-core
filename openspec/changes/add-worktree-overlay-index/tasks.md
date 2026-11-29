# Tasks

Every task is test first: the failing test is its own commit, then the fix.

## 1. Worktree identity and branch

- [ ] 1.1 `parse_gitlink` in `scan_logic.rs`: directory, linked worktree (gitdir + commondir, relative and absolute),
      submodule gitlink, malformed file. Unit tests on temp dirs built with real `git worktree add`.
- [ ] 1.2 `process_git_folder` reads a worktree's branch from `<gitdir>/HEAD`. Test: a worktree folder gets its
      branch, not NULL.
- [ ] 1.3 DDL: `folders.base_folder_id` (FK, `on delete set null`, partial index). Covered by the cascading-FK index
      test.
- [ ] 1.4 Scan sets `base_folder_id` when the base work tree is an indexed folder, and clears it when not.
- [ ] 1.5 Watcher maps `<common>/.git/worktrees/<name>/HEAD` to its worktree (via that dir's `gitdir` file) and
      reconciles it. Extend `branch_switch_reconcile_target` and `is_branch_switch` tests.
- [ ] 1.6 Verify live: the 9 `lanes/` worktrees report their branches and their base.

## 2. One checkout per repository by default

- [ ] 2.1 `folder_ids_for_workspace` excludes folders with a base. Test: workspace with a base and an overlay
      returns the base only.
- [ ] 2.2 MCP sends its cwd folder; a scope resolved from an overlay cwd reads the overlay. Test both directions.
- [ ] 2.3 A repository or folder name that names an overlay reads the overlay.
- [ ] 2.4 Verify live: `search is_checkout` returns 1 hit from `sensei/`, and 1 from a worktree cwd.

## 3. Overlay storage and resolution

- [ ] 3.1 DDL: `sensei.overlay_removed_files (folder_id, file_path)`, primary key on both, `folder_id` cascade.
- [ ] 3.2 `checkout_view(folder_id)` resolver: overlay id, base id, shadowed paths. Unit tests on each row of the
      D4 table.
- [ ] 3.3 Scan diffs against the base and writes overrides and removals only.
- [ ] 3.4 Two-tier call resolution from overlay code (overlay, then unshadowed base). Test: a call from an override
      into an untouched base file resolves to the base node.
- [ ] 3.5 Overlay reads: search, callers, callees, impact, symbol lookup go through `checkout_view`. Test per read:
      overridden symbol shows the overlay version; removed file's symbols are absent; base callers of an
      overridden symbol are mapped.
- [ ] 3.6 Base re-index nulls and re-resolves overlay edges into it.
- [ ] 3.7 Convert existing full copies (D7), batched per file. Test: a full copy converts to the same view.
- [ ] 3.8 Verify live: worktree node counts drop to their diverged files; removing a worktree takes seconds.

## 4. Follow the base

- [ ] 4.1 `OverlayRediff` task and the base-change fan-out.
- [ ] 4.2 Override dropped when the base catches up; added when the base moves away; removal when the base gains a
      path the worktree lacks.
- [ ] 4.3 Base branch switch re-diffs its overlays.
- [ ] 4.4 Verify live: edit a file on develop that a worktree has not touched; the worktree view follows.

## 5. Ship

- [ ] 5.1 CHANGELOG, `docs/guide` indexing page, `folders` table comment (`branch` and `base_folder_id`).
- [ ] 5.2 Full suite, clippy, fmt; install; release.
