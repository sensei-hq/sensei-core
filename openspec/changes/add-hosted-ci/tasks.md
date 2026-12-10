# Tasks: add-hosted-ci

## 1. Red: shape the workflow contract

- [x] 1.1 Draft `.github/workflows/rust.yml` with `push` (`main`, `develop`) and `pull_request` triggers, `contents: read`, per-ref concurrency, `persist-credentials: false` on every checkout, toolchain components `clippy, rustfmt`, and `lint` + `test` jobs pinned to the shell's action SHAs; validate with `openspec validate add-hosted-ci`, then run `python3 -c` asserting the trigger keys (`d = yaml.safe_load(...); assert True in d or 'on' in d, and 'push'/'pull_request' present` — `safe_load` turns `on:` into `True`), `grep -rn 'run:.*\${{'` returning no matches, and every `uses:` line matching a 40-char SHA.
- [x] 1.2 Confirm `make test-fast` needs no database in a clean container shape (no `services:` block, no `TEST_DATABASE_URL`) by running `make test-fast` locally with `env -u TEST_DATABASE_URL -u SENSEI_DATABASE_URL` and confirm exit 0 with the `SKIPPED` lines for `check-jira-fields-script` and `test-db-apply` visible.

## 2. Green: land the workflow

- [x] 2.1 Add the `lint` job steps (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo audit`) plus all nine gates individually — `make check-no-fabrication check-doc-links check-ddl-grants check-ddl-comments check-tracker-docs check-jira-fields-script check-leak-guard check-relay-ratchet check-sql-in-layer` (no aggregator exists) — reusing the exact `make` targets; run all nine locally and confirm each exits 0.
- [x] 2.2 Add the `test` job step (`make test-fast`) with no services; run the full `make test-fast` locally and confirm exit 0 with `SKIPPED` lines visible, recording the output for the PR.

## 3. Verify

- [x] 3.1 Push the branch, open a PR against `develop`, and confirm `lint` and `test` checks appear and go green on GitHub; document the branch-protection settings to apply (required status checks: `lint`, `test`) in the PR body.
