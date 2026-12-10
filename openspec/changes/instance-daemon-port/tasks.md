# Tasks: instance-daemon-port

## 1. Red: the port ignores the instance

- [ ] 1.1 In `crates/foundation/src/config.rs`'s existing combined test `config_instance_override_and_defaults` (the module's env-mutating idiom: one function sets env inline — there is no serial-test dependency and separate env-mutating tests would race it), add: under `SENSEI_INSTANCE=e2e`, `from_env().daemon_port` is 7745. Add pure-function tests for `daemon_port_for_instance` (None → 7744; `Some("")` → 7744; e2e → 7745; unknown name deterministic in 18000..18899 and never 7744; same name twice → same port). Note the existing line-625 assertion (`daemon_port` 7744 under `e2e`) gets updated to 7745 in 2.1. Run `cargo test -p sensei-foundation config` and confirm the new cases fail (the function does not exist yet).

## 2. Green: derive the port

- [ ] 2.1 Add `daemon_port_for_instance` + hand-rolled FNV-1a (`fnv1a_64`: offset basis 14695981039346656037, prime 1099511628211, wrapping) exactly per design.md, wire it into `from_env()` (`daemon_port_for_instance(instance.as_deref())` — note `from_env` already filters empty instances), replace the "port is NOT affected" doc header with the isolation rule (DB + data dir + derived port), and update the existing line-625 expectation from 7744 to 7745 under `e2e`. Run task 1.1 tests green. Confirm no other behavior changed (prod reads 7744 everywhere; `resolve_daemon_url` untouched; collision of unknown-name hashes is a stated non-goal).

## 3. Verify

- [ ] 3.1 Run the full gates (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `make test-fast`) and confirm zero failures.

## 4. Merge and release (each step human-gated)

- [ ] 4.1 Push the branch, open a PR to `develop`, and merge once `make ci` and the `rust` GitHub workflow are green. Human approval required before the merge. The PR does not close a core issue (there is no core issue for this; the issue it enables is sensei #14, owned by the companion change).
- [ ] 4.2 Release the core patch: `make release-core v=0.29.5` (workspace is 0.29.4). Human approval required before the tag push. The sensei pin bump to `core-v0.29.5` is owned by the companion sensei change (`separate-e2e-run` batch) — not this plan.
