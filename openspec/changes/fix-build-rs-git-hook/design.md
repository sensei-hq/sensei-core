# Design: fix-build-rs-git-hook

## Root cause (verified by reading `crates/foundation/build.rs`, 2026-12-10)

```rust
fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git").arg("-C").arg(root).args(args).output() ...
}
```

`std::process::Command` inherits the parent environment by default. Inside a git hook, `GIT_DIR`/`GIT_INDEX_FILE` are exported for the consumer's worktree; `git -C <core root> ls-files database` then resolves the repository from those variables instead of `<core root>` (git's `-C` changes directory but the env overrides repository selection). The listing comes back empty for `database/`, `count` stays 0, and `assert!(count > 0, "no schema files found under database/")` panics. The same redirect poisons the `rev-parse --path-format=absolute --git-path index` call, which is why the emitted `cargo:rerun-if-changed` names the consumer's worktree index.

`is_shipped` lives in `src/schema_select.rs` and is already shared into `build.rs` via `include!` (build.rs:12) — this plan leaves it untouched.

## Fix

In `git()`, chain `.env_remove("GIT_DIR").env_remove("GIT_INDEX_FILE").env_remove("GIT_WORK_TREE").env_remove("GIT_OBJECT_DIRECTORY").env_remove("GIT_COMMON_DIR")` on the `Command`. Committed set: exactly these five; revisit only via a new issue if a future git release adds another repository-selection variable. Nothing else about the helper changes — same args, same panic text.

## Test (subprocess, matching the repo idiom)

Existing `crates/foundation/tests/` tests spawn `Command` (see `fingerprint_script.rs`) — no test uses `include!`. The test therefore reproduces the symptom through the real build path, no extraction:

**`crates/foundation/tests/build_rs_git_env.rs`.** One serial test:
1. Fixture: `tempfile::tempdir()` + `git init -q <tmp>/other` (no commits needed — `GIT_DIR` is the poison).
2. Poisoned build: `cargo build -p sensei-foundation -vv` with `CARGO_TARGET_DIR=<tmp>/target` (forces a cold build of this crate), `GIT_DIR=<tmp>/other/.git`, `GIT_INDEX_FILE=<tmp>/other/.git/index`, `GIT_WORK_TREE=<tmp>/other`, `GIT_OBJECT_DIRECTORY=<tmp>/other/.git/objects`, `GIT_COMMON_DIR=<tmp>/other/.git`. `-vv` is load-bearing: it is the level at which cargo prints build-script stdout, which is where `cargo:rerun-if-changed` appears.
3. Assertion predicate (single, exact): the build exits 0 AND stdout contains a line `cargo:rerun-if-changed=<core root>/.git/index` AND does not contain `<tmp>/other` in any `rerun-if-changed` line.

Red first: run the same test against the unstripped `git()` (build.rs unchanged) → the build panics with "no schema files found under database/" (exit ≠ 0) → test fails. Then strip the vars → green. Test env vars are process-global, so the binary holds exactly this one test (no parallelism hazard).

`tempfile` is already a dev-dependency of the workspace (verify in `crates/foundation/Cargo.toml` at implementation; if absent, it is added — that is the only dependency change this plan allows).

## Non-goals

- No change to the schema-embedding logic, panic text, or `rerun-if-changed` semantics.
- No runner-wide env sanitizing beyond the `git()` command.
- No change to `crates/indexer/build.rs` (no git use) or `src/schema_select.rs`.
- No extraction of helpers into shared modules (rejected: the subprocess test matches the repo idiom and covers the real path).
