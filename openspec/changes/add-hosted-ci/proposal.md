# Proposal: add-hosted-ci

## Why

The core has no hosted Rust CI: only `dojo-db` (nightly, DB-only) and `placement-floor` (nightly, minutes-long) run on GitHub, so `cargo fmt`, `cargo clippy -D warnings`, the static gates, and `make test-fast` pass only on developer machines and the pre-commit hook. A `--no-verify` push or a Windows/macOS-only toolchain slips through green.

## What Changes

- New `.github/workflows/rust.yml` mirroring the shell's `rust.yml` shape: a fast `lint` job (`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo audit`, the `make check-*` gates) on `push` to `main`/`develop` and `pull_request`, plus a `test` job running `make test-fast` (no database, same as the pre-commit hook).
- Branch protection on `main` required to pass `lint` and `test` is an out-of-band GitHub setting (documented, not applied by this change).

## Capabilities

### New Capabilities

- `hosted-ci`: hosted, path-independent quality gates for the core — format, lint, advisory scan, static checks, and no-DB tests — running on push and PR.

### Modified Capabilities

- None (fresh OpenSpec root inventory for this concern; existing `verify-*` changes are unrelated).

## Impact

- New file: `.github/workflows/rust.yml`. No code, schema, or version change.
- Uses only already-present `make` targets (`check-*`, `test-fast`); no new tooling beyond `dtolnay/rust-toolchain`, `Swatinem/rust-cache`, `taiki-e/install-action` as the shell workflow does.
- Windows job, coverage upload, and the database suite remain later work (out of scope).
