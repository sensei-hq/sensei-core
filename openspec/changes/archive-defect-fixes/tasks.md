# Tasks: archive-defect-fixes

Baselines recorded before implementation (2026-12-12): re-run at start
and record exact counts — `cargo test -p sensei-indexer --lib
compiler_session`, `cargo test -p sensei-indexer --lib scan_logic`,
`cargo test -p sensei-store --lib dojo`, `cargo test -p sensei-engine
--lib dojo_sync` (with the Makefile's `SENSEI_FRONT_ENDS` env), plus
`cargo clippy`/`cargo fmt --check` clean. Zero-errors policy: separate
red and green commits per defect group; final gates green before PR.

## 1. Red tests (all five defects, one commit per group)

- [ ] 1.1 #592: new fakes beside `Counting` (compiler_session.rs:880)
  — two-config success, creates-output-then-exits-nonzero, and
  garbage-bytes (parse failure). Each asserts by unique
  sanitized-root prefix delta in `temp_dir()/sensei-compiler`
  (before == after), race-free against concurrent compiles (:1946).
  Run → red (files remain).
- [ ] 1.2 #587: unit-pin the remaining-time helper (exhausted → error
  naming the shared budget; fresh → ≈COMPILE_TIMEOUT) + fake-engine
  test via direct in-module `compile_inner` with an expired deadline:
  the subprocess counter file gains no entry for the second config
  (`Counting::compile()` is pure construction; the `sh` subprocess is
  the observable). Run → red (helper absent).
- [ ] 1.3 #584: scan_logic test (:1062): `subfolder_tree` output equals
  (depth, path) order for a tree with several same-depth siblings.
  (Sortedness is the red — same-set HashSet iteration is stable
  in-process, so two-call equality would pass pre-fix.) Run → red.
- [ ] 1.4 #582: store test (dojo_tests.rs beside :139): heartbeat=true
  stamps `last_heartbeat_at`, false leaves it. dojo_sync wiring tests
  via `sync_persona` + `StubPlane` (:1129, patterns :2403/:2489):
  plan-success → row `healthy`+heartbeat; empty-offer → same;
  push credential-refusal (401/403) after plan success → row `error`
  (overwrites the same-cycle `healthy`); partial acceptance →
  stays `healthy`. Pure classifier unit test for the token branch
  (`AuthError::needs_sign_in` mapping + typed `persona_token`
  return; pattern :1662). No memberships-wrapper DB test (no
  harness there; covered transitively). Run → red (signature/wiring absent).
- [ ] 1.5 #590: no red test (DDL deletion); record the pre-state grep
  (`finding_classes` in exactly the .ddl + design.dbml:2115, over
  `database/ddl/` + `design.dbml` + `crates/`) in the commit/PR body.

## 2. Green: indexer fixes (#592, #587, #584)

- [ ] 2.1 `compile_inner`: synchronous drop guard (std::fs remove in
  `Drop`) armed before each config write, covering run/read/parse
  exits and future-drop. Run 1.1 green.
- [ ] 2.2 Deadline at `compile_packages` entry threaded through
  `compile_root` → `compile_inner` and `compile()`'s flight (first
  caller's deadline owns the flight; joiners inherit); `project_for`
  gets a fresh deadline. Every `run()` gets
  `min(own timeout, remaining)` — locate and resolve included;
  exhausted → named-budget error before spawning. Run 1.2 green.
- [ ] 2.3 `subfolder_tree`: sort by `(depth, path)`. Run 1.3 green.
- [ ] Run full `sensei-indexer` lib tests + clippy + fmt.

## 3. Green: sync_status producer (#582)

- [ ] 3.1 Store: `set_dojo_sync_status(id, status, heartbeat)` stamps
  `last_heartbeat_at` conditionally in one UPDATE. Update existing
  callers. Run 1.4 store pin green.
- [ ] 3.2 Engine: fan-out helper over a persona's memberships
  (`persona_memberships` :761–768 `"id:tenant_key"` strings → parse
  UUID prefix, skip+warn malformed), best-effort per row + warn.
  Wire: plan success (`mark_synced` :734) and empty-offer (:568–571,
  over existing rows even if the join failed) → `healthy`+heartbeat;
  `persona_token` returns `Result<String, AuthError>` (typed;
  :252/:315–339 reworked) stamped `error` iff `needs_sign_in`
  (live_session.rs:64–72); refusal stamp inside
  `record_plane_failure` (:499–521) covering :600/:800/:1372 at any
  stage → `error`, no heartbeat. Transient failures (unreadable,
  unreachable, partials) and the swallowed join step (:535) write
  nothing. Run 1.4 wiring/classifier tests green.
- [ ] 3.3 DDL comments for `sync_status`/`last_heartbeat_at` describe
  the producer (incl. "no stale derivation yet").
  `make test-template` + `make test-db` green.

## 4. Green: orphan DDL (#590) + one dbml regen

- [ ] 4.1 Delete `database/ddl/table/staging/finding_classes.ddl`.
- [ ] 4.2 Regenerate `database/design.dbml` with `dbd dbml` in
  `database/` (NOT `make test-template` — that runs `dbd deploy`).
  One regen covering 4.1 + 3.3 together; diff must be exactly the
  table removal + two comment rewrites.
- [ ] 4.3 `make test-template`, `make test-db`,
  `make check-ddl-comments check-no-fabrication check-sql-in-layer`
  green; `grep -rn finding_classes database/ddl database/design.dbml
  crates/` empty (backup dumps excluded — historical, never rewritten).

## 5. Gates, PR, release

- [ ] 5.1 `make test-fast` (core) + full affected suites; clippy/fmt
  clean. Update CHECKPOINT (sensei repo mirror per project rules).
- [ ] 5.2 File the #588 bar-harness issue (spec 28) in sensei-core.
- [ ] 5.3 PR core develop → merge; `make release-core v=0.29.8`;
  close core #5 citing fixes + audit record + #588 spin-out.
