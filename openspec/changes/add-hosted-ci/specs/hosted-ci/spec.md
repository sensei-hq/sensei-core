# Spec Delta

## Purpose

Hosted CI gives the core the same push/PR quality gates the shell already has, so format, lint, advisory, static-check, and no-database test failures are caught on GitHub instead of only on a developer's machine.

## ADDED Requirements

### Requirement: Push and pull requests run format, lint, audit, and static gates

On every `push` to `main`/`develop` and every `pull_request`, the repository SHALL run format, lint, audit, and each existing static gate by name without requiring a database. There is no `make check-*` aggregator target; each gate runs individually.

#### Scenario: Format or lint failure fails the hosted lint job

- **WHEN** a push introduces a formatting or Clippy `-D warnings` violation
- **THEN** the hosted lint job fails

#### Scenario: Static gate failure fails the hosted lint job

- **WHEN** a push breaks a named `make check-*` gate (for example a doc link to an untracked file)
- **THEN** the hosted lint job fails with the gate's own output

### Requirement: Push and pull requests run the no-database test target

On every `push` to `main`/`develop` and every `pull_request`, the repository SHALL run `make test-fast` (the pre-commit hook target: `test-crates-fast` over `sensei-foundation`, `sensei-model`, `sensei-transcript`, plus `test-db-apply`) with no database service required. In CI the expected outcome is green with the loud `SKIPPED` lines from `check-jira-fields-script` (no `../sensei` sibling) and `test-db-apply` (no database, exit 69), not executed tests.

#### Scenario: No-database test failure fails the hosted test job

- **WHEN** a push breaks a `test-crates-fast` test
- **THEN** the hosted test job fails without any database service in the job

#### Scenario: Database-less skips stay green but visible

- **WHEN** CI runs `make test-fast` with no database and no sibling checkout
- **THEN** `check-jira-fields-script` and `test-db-apply` print their `SKIPPED` lines, the job exits 0, and the log shows the skips (never a silent pass)

### Requirement: Least-privilege, input-safe workflow file

The workflow SHALL use least-privilege permissions (`contents: read`), per-ref concurrency with cancel-in-progress, pinned action versions, `persist-credentials: false` on every checkout, and pass event-derived values (if any) through `env:` rather than interpolating untrusted input into `run:` blocks. Toolchain components for the lint job SHALL be `clippy, rustfmt`.

#### Scenario: Workflow inputs grep passes

- **WHEN** a reviewer runs the inputs gate from task 1.1 (`grep -n '${{ '` over the workflow must return no `run:` line matches, and every `uses:` pins a full SHA)
- **THEN** zero `run:` lines interpolate an expression and every checkout sets `persist-credentials: false`
