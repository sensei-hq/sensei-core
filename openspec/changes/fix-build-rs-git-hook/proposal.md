# Proposal: fix-build-rs-git-hook

## Why

`sensei-foundation`'s `build.rs` embeds the database schema by running `git -C <root> ls-files database` in its `git()` helper. When a consumer builds the core inside a git hook (sensei's pre-commit runs `cargo test`), git has exported `GIT_DIR` / `GIT_INDEX_FILE` for the worktree, the build script inherits them, and it reads the *consumer's* repository instead of the core checkout — finds no `database/` files and panics with "no schema files found under database/". The build script's own `cargo:rerun-if-changed` line proves the redirect (it names the consumer's worktree index). CI is unaffected (no hooks); only cold builds inside hooks hit it, e.g. the first commit in a fresh worktree or right after the pin moves. The workaround (build once outside the hook) is fragile — every pin bump re-arms it.

## What Changes

- The `git()` helper removes the ambient git environment (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY`, `GIT_COMMON_DIR`) from the command it spawns, so `-C <root>` decides the repository regardless of the caller.
- A subprocess integration test (the repo's `Command`-spawn idiom) reproduces the real symptom: it runs `cargo build -p sensei-foundation -vv` with the ambient git variables pointed at a second repository and asserts the build succeeds and `rerun-if-changed` names the core's own index. No helper extraction (rejected: `include!` test extraction matches no existing test idiom here).

## Capabilities

### New Capabilities

- `build-env-hygiene`: what the foundation build script guarantees about the git repository it reads, no matter who invokes the build.

### Modified Capabilities

- None.

## Impact

- Affected code: `crates/foundation/build.rs` (five `.env_remove` lines in `git()`), new `crates/foundation/tests/build_rs_git_env.rs`, maybe `tempfile` dev-dependency. No runtime, API, or schema change.
- The only other `build.rs` in the workspace (`crates/indexer`) runs `cc`, not git — unaffected.
- Requires a sensei pin bump to reach consumers, released as a core patch in this batch.
