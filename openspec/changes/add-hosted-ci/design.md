# Design: add-hosted-ci

## Context

The core is published as `sensei-hq/sensei-core` (FSL-1.1-ALv2) and consumed as a git dependency at `core-v*` tags. Its `.github/workflows/` holds `dojo-db.yml` (nightly DB deploy rehearsal) and `placement-floor.yml` (nightly, minutes-long placement floor) only. `Makefile` already defines the gate surface (`test-fast`: `check-relay-ratchet`, `check-sql-in-layer`, `check-no-fabrication`, `check-doc-links`, `check-ddl-grants`, `check-ddl-comments`, `check-leak-guard`, `check-tracker-docs`, `check-jira-fields-script`, `test-crates-fast`, `test-db-apply`). The shell's `rust.yml` (lint job: fmt, clippy, `cargo audit`, `make check-*`; then test jobs) is the shape to mirror, minus shell-only checks. See `proposal.md` for the motivation and `specs/hosted-ci/spec.md` for the contract.

## Goals / Non-Goals

**Goals:**

- One new `rust.yml`: fast `lint` job + database-free `test` job on push (`main`, `develop`) and `pull_request`, with the shell workflow's security posture (least-privilege, concurrency, pinned actions, no untrusted interpolation).
- Reuse `make` targets verbatim so CI and the pre-commit hook check the same gates.

**Non-Goals:**

- A database-backed `test` job, Windows legs, coverage upload, or the placement floor moving here (all remain later work).
- Applying branch protection (GitHub setting, applied by a human after merge; documented in the PR).
- Any Rust, DDL, or version change.

## Decisions

- **Mirror the shell `rust.yml` and drop shell-only steps** (Tauri audit second lockfile, brew/tap checks, `test-app-unit`, dojo DB). Rationale: one established shape, only core-meaningful gates kept; avoids a second invented CI idiom.
- **Two jobs (`lint`, `test`) mirroring the shell split** so a format/lint failure reports in minutes instead of behind the test suite. The `test` job runs `make test-fast` (no `services:` block), proving the no-DB property by having nothing to connect to. The nine `check-*` gates run in both jobs by design: `lint` lists them individually (there is no aggregator), and `test` re-runs them via `test-fast`'s prerequisites — accepted duplication cost, so a `--no-verify` push is caught even if the `lint` job is skipped, and a green `test` job means the hook's exact target passed.
- **Copy pinned action SHAs from the shell workflow** (`actions/checkout`, `dtolnay/rust-toolchain`, `Swatinem/rust-cache`, `taiki-e/install-action`) rather than inventing new pins.

## Risks / Trade-offs

- [Risk] The core `Makefile`'s `test-fast` includes `test-db-apply`, which may need local files CI lacks. → Mitigation: the `test` job runs on `ubuntu-latest` with `make test-fast` exactly as the hook does; if a step needs a service, it fails loudly in CI and the fix is a workflow-local prerequisite (recorded as a follow-up, not a silent skip).
- [Risk] `cargo audit` advisory failures unrelated to the change block every PR. → Mitigation: audit runs in the lint job like the shell; advisories are pinned via the existing `.cargo/audit.toml` policy, and a red audit is a real signal, not noise.
- [Trade-off] CI minutes increase on every push. → Mitigation: lint job is fast and runs alone; cancel-in-progress keeps stale runs from piling up.
