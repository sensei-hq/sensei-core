# Proposal: verify-host-login

## Why

On Windows the database health checks run Postgres tools inside the `sensei-pg` container, where the image trusts local connections, so they never test the login the daemon actually uses: TCP to the published port with `PGUSER`/`PGPASSWORD` from `~/.sensei/.env`. `/api/health` can report ready while the daemon runs degraded with `password authentication failed` (sensei-hq/sensei#7).

## What Changes

- A foundation-level host-login probe that connects the way the daemon does (the configured URL, credentials from the environment) and runs `select 1`, returning a classified outcome (password-auth failure vs any other failure).
- Error classification of Postgres's `password authentication failed` into a distinct variant so callers can show the password-reset remedy instead of a raw error.

## Capabilities

### New Capabilities

- `host-login`: host-side Postgres login verification for the daemon's connection path, including password-auth classification.

### Modified Capabilities

- None (fresh concern; `database.rs` setup steps are unchanged).

## Impact

- New code: `crates/foundation/src/host_login.rs` (module added to `lib.rs`), unit tests for URL reuse + classification + remedy inputs; no version change.
- New dependency: `sensei-foundation` gains `sqlx-postgres = { workspace = true }` (the daemon's own driver; dbd-core already carries sqlx).
- Existing behavior unchanged: `setup()`, `pg_container`, deploy paths untouched. The shell wires the probe in a companion change (`sensei/openspec/changes/fix-startup-remedies`).
