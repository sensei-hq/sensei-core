# Tasks: verify-host-login

## 1. Red: classification and URL reuse

- [x] 1.1 Add `crates/foundation/src/host_login.rs` with `HostLoginError` (`PasswordAuth(String)`, `Other(String)`) and `classify(error: &str) -> HostLoginError` mapping `password authentication failed` → `PasswordAuth`, anything else → `Other`; unit tests for both cases; run `cargo test -p sensei-foundation host_login` and confirm the password-auth case fails before the mapping exists (the `Other` default passes from the start by construction).
- [x] 1.2 Add a test that the probe URL is exactly `config::database_url(db_name)`'s output (no second builder) and that a `database_url` error maps to `HostLoginError::Other`; run the same test target and confirm it fails before the probe function exists.

## 2. Green: the probe

- [x] 2.1 Add `sqlx-postgres = { workspace = true }` to `crates/foundation/Cargo.toml` and `pub fn host_login_probe(db_name: &str) -> Result<(), HostLoginError>` (sync wrapper, current-thread runtime, `select 1` on a single `PgConnection` against the shared URL, each of connect/query wrapped in `tokio::time::timeout(DEFAULT_CHECKER_TIMEOUT)`, closed after the query); wire the module in `lib.rs`; run task 1.1/1.2 tests and confirm green.
- [x] 2.2 Emit no password anywhere in the outcome (test: `PasswordAuth` text contains the Postgres message and not the env password value); run `cargo test -p sensei-foundation host_login` green.
- [x] 2.2b Add a DB-backed gated test proving the live path (success with correct credentials, `PasswordAuth` with a wrong password, `Other` on an unreachable port); the test runs in `make test` (skips without a database) and is not part of `test-fast`.

## 3. Verify

- [x] 3.1 Run the full gates (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `make test-fast`) and confirm zero failures.
