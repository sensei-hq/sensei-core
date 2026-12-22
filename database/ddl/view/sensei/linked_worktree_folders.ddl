set search_path to sensei, extensions;

create or replace view linked_worktree_folders as
select f.id  as folder_id
     , wt.id as worktree_id
  from sensei.folders wt
  join sensei.folders main
    on main.kind = 'git'
   and main.git_common_dir = wt.git_common_dir
   and sensei.canonical_path(main.git_common_dir) = sensei.canonical_path(main.abs_path) || '/.git'
  join sensei.folders f
    on f.id = wt.id
    or sensei.path_is_below(f.abs_path, wt.abs_path)
 where wt.kind = 'git'
   and wt.git_common_dir is not null
   and sensei.canonical_path(wt.git_common_dir) <> sensei.canonical_path(wt.abs_path) || '/.git';

comment on view linked_worktree_folders is
'Every folder inside a linked git worktree whose MAIN checkout is also indexed, with the worktree''s root folder.

## Why

A linked worktree shares its repository with the main checkout, so it shares the workspace too, and a workspace read
returned each symbol once per checkout (live, 2026-11-28: one function, 9 hits). A workspace scope reads the main
checkout and leaves these folders out; a request from inside a worktree, or one that names it, reads exactly these.

## How a worktree is recognised

- `folders.git_common_dir` is the repository store a checkout reads from, written by the scan from its gitlink.
- The MAIN checkout is the one whose store is its own `.git` (`git_common_dir = abs_path || ''/.git''`).
- A worktree is a `git` folder sharing that store with a different path.
- A worktree whose main checkout is NOT indexed is absent here on purpose: it is the only copy of that code, so it
  stays in the workspace scope.

Part of openspec/changes/add-worktree-overlay-index (phase 2).';
