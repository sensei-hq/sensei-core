# Design: verify-host-login

## Context

`pg_container::pg_tool` runs `psql`/`createdb`/`pg_isready` inside the `sensei-pg` container on Windows with `PGPASSWORD` from the environment; inside the container the image trusts local connections. The daemon never uses that path: it connects via sqlx over TCP to the published port (`config::postgres_port`, sensei-hq/sensei#2) with `PGUSER`/`PGPASSWORD`. See `proposal.md` and `specs/host-login/spec.md`.

## Goals / Non-Goals

**Goals:**

- A sync-callable probe in `sensei-foundation` that performs the daemon's connect + `select 1` and classifies auth failure distinctly.
- Unit-testable pieces (URL reuse, classification, no-secrets) with no database; the live connect is exercised by DB-backed tests only.

**Non-Goals:**

- Changing `setup()`, deploy, or container lifecycle (untouched).
- Changing the `Result<(), String>` convention for existing APIs (new enum is additive).
- Rendering remedies (shell-owned `Remedy` type).

## Decisions

- **New module `host_login.rs` + `pub enum HostLoginError { PasswordAuth(String), Other(String) }`.** Mirrors the existing function-per-module shape (`pg_container`, `database`). Classification matches Postgres's own `password authentication failed` wording (no localized message). `tokio::runtime` current-thread (as `deploy_with_source` does) for the sqlx connect, so sync callers in bootstrap can call it directly; `async` variants are not needed.
- **Reuse `config::database_url(db_name)`** for the URL so the probe can't drift from the daemon's. A `database_url` error becomes `HostLoginError::Other` (it cannot contain Postgres's auth text). Connect is a single `PgConnection` (no pool), closed after `select 1`; connect and query each wrapped in `tokio::time::timeout(DEFAULT_CHECKER_TIMEOUT)` (5s, from `process_util.rs`).
- **Dependency: `sqlx-postgres = { workspace = true }` added to `sensei-foundation`.** Foundation has no sqlx entry today (only dbd-core carries it transitively); the probe needs the daemon's own driver so it succeeds wherever the daemon can.

## Risks / Trade-offs

- [Risk] sqlx connect against a real database hangs the check. → Mitigation: use the same bounded timeout as other probes (`DEFAULT_CHECKER_TIMEOUT`); the probe is a check, not a deploy.
- [Risk] Error-text classification language drift if Postgres changes wording. → Mitigation: match the documented substring; unknown errors fall back to `Other` (raw error shown), never a false auth remedy.
- [Trade-off] Sync-over-async runtime per probe call. → Mitigation: single `select 1`; matches `deploy_with_source` precedent.
