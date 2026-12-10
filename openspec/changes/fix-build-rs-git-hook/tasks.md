# Tasks: fix-build-rs-git-hook

## 1. Red: the build reads the wrong repository under a hook environment

- [ ] 1.1 Add `crates/foundation/tests/build_rs_git_env.rs`: one serial test that `tempfile`-creates a second repo (`git init`), then runs `cargo build -p sensei-foundation -vv` with `CARGO_TARGET_DIR` isolated and `GIT_DIR`/`GIT_INDEX_FILE`/`GIT_WORK_TREE`/`GIT_OBJECT_DIRECTORY`/`GIT_COMMON_DIR` pointed at the second repo; assert exit 0 and that stdout's `rerun-if-changed` names the core's own index, never the second repo's. Run `cargo test -p sensei-foundation --test build_rs_git_env` against the unchanged `build.rs` and confirm it fails (build panics: "no schema files found under database/").
- [ ] 1.2 Verify `tempfile` is a dev-dependency of `sensei-foundation`; if it is not, add it (the only dependency change this plan allows). Confirm `git init` exists on the test machine (it must — the build already requires git).

## 2. Green: strip the ambient git environment

- [ ] 2.1 Chain `.env_remove(...)` for all five variables in `git()`; run the 1.1 test green. Confirm no other behavior changed (same args, same panic text, `is_shipped` untouched).

## 3. Verify

- [ ] 3.1 Run the full gates (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `make test-fast`) and confirm zero failures.

## 4. Merge and release (each step human-gated)

- [ ] 4.1 Push the branch, open a PR to `develop`, and merge once `make ci` and the `rust` GitHub workflow are green. Human approval required before the merge.
- [ ] 4.2 Release the core patch: `make release-core v=0.29.4` (workspace is 0.29.3). Human approval required before the tag push. The sensei pin bump to `core-v0.29.4` is owned by the companion sensei change (`fix-wizard-linux-window` batch, its own release step) — not this plan.
- [ ] 4.3 After 4.2, close sensei-core #2 with the test + release reference. Human approval required before closing.
