# Proposal: archive-defect-fixes

## Why

Core #5 carries ten pre-split archive defects (#582, #583, #584,
#586, #587, #588, #589, #590, #591, #592). A 2026-12-12 audit against
current code (`compiler_session.rs`,
`scan_logic.rs`, `dojo_sync.rs`, DDL) found six still true. Until they
are fixed, core #5 cannot close and the split reconcile (#18 sensei)
has no core half.

Verified 2026-12-12:

- **#592 SCIP leak — still true.** `compile_inner`
  (`crates/indexer/src/compiler_session.rs:464`) writes per-config
  `.scip` + `.config.json` outputs under `temp_dir()/sensei-compiler`
  and reads them back (`:503`) with no removal anywhere in the file.
  Measured on this machine: 3.2G in that folder.
- **#590 seed files — still true (residue).**
  `database/ddl/table/staging/finding_classes.ddl` names a seed file
  (`database/import/staging/finding_classes.jsonl`) and an import
  procedure (`staging.import_finding_classes()`); neither exists.
  Commit `ea1bea36` deleted both with the relay schemas and left the
  staging table. No core table, crate, or test references it (only
  `design.dbml` mirrors the DDL).
- **#587 parse budget — residual.** Tiered budgets exist and the
  executor enforces the 1800s compile-task budget
  (`crates/engine/src/tasks/mod.rs:431`), but each of the three Rust
  configs gets its own 1800s (`compiler_session.rs:24`, used at
  `:502`), so one compile can burn 3× the outer budget in compiler
  subprocesses while the task is already abandoned.
- **#584 ordering — residual.** `subfolder_tree`
  (`crates/indexer/src/scan_logic.rs:386`) collects a `HashSet` and
  sorts by component count only, so sibling creation order varies per
  run. The main pipeline sorts (depth, then path).
- **#582 status early — still true.** The join writes
  `authenticating` once (`crates/engine/src/tasks/dojo_sync.rs:459`);
  the only setter (`dojo::memberships::set_sync_status`,
  `crates/engine/src/dojo/memberships.rs:204`) has no production
  caller, and nothing writes `last_heartbeat_at` anywhere — the DDL
  comments say so plainly (`dojo_memberships.ddl:55`). Every
  membership row is permanently `authenticating` with a NULL heartbeat.

Closed by the audit, no code change in this batch:

- **#591 dbd view parse — fixed.** Views map at
  `crates/indexer/src/lang/sql/facts.rs:72`; the import test
  (`dbd_import.rs:242`) walks every DDL file, views included.
- **#586 placement — fixed (mechanism).** Step decision, provisional
  placement pass, and the non-blocking check are all in place
  (`process.rs:371/:555/:709`, `compiler_session.rs:316`). Its live-
  completion residue is #587's shared deadline, fixed here.
- **#589 crew FK — superseded.** `ea1bea36` removed the relay
  `crews.ddl`/`lanes.ddl` from core; the defect, if it persists, lives
  in the relay repository, not core.
- **#583 Playwright kernel — superseded in core.** Core holds no
  Playwright harness (`scripts/split/repos.toml:40` assigns `app/` to
  the sensei repository). Sensei #18 picks it up.

#588 (common bar for every language) is **not** fixed here: its spec
(`docs/spec/indexer/28-a-common-bar-for-every-language.md`) is ready
and large (per-language corpus + B1–B9 harness + measured
`capability_matrix()`), so this batch files it as a standalone core
issue and closes #5 against the five fixes plus this record.

## What Changes

- **Compiler temp cleanup (#592).** A synchronous drop guard armed
  before each config write removes that config's `.scip` and
  `.config.json` on every exit — success, error, and future
  cancellation (executor abandonment drops the future; the guard's
  `Drop` still runs). Removal is best-effort: a failed removal never
  fails the compile. Permit-acquire and compiler-resolve failures
  precede file creation, so no cleanup applies there.
- **Orphan staging table removed (#590).** Delete
  `database/ddl/table/staging/finding_classes.ddl`; regenerate
  `database/design.dbml`; `dbd diff` clean; template DB rebuilt.
  The seed is not restored — its target table left core with relay.
- **One compile deadline (#587).** `compile_packages` records one
  deadline at entry (1800s, `COMPILE_TIMEOUT`); every subprocess run
  under it — locate, resolve, and each compiler config — receives
  only the remaining time. The deadline threads through `compile()`'s
  flight layer (first caller's deadline owns the flight; joiners
  inherit it); `project_for` uses a fresh deadline. Exhaustion fails
  the step before spawning, with an error naming the shared budget.
  Permit/turn-lock waits are charged indirectly via the first
  remaining-time check after acquiring them.
- **Deterministic sibling order (#584).** `subfolder_tree` sorts by
  `(depth, path)`; parents still precede children.
- **sync_status producer (#582).**
  - Store: `set_dojo_sync_status` gains a heartbeat stamp —
    `last_heartbeat_at = now()` in the same UPDATE when the sync
    succeeded (signature: `set_dojo_sync_status(id, status,
    heartbeat: bool)`; only callers are the memberships wrapper and
    one store test).
  - Engine: `memberships::set_sync_status` (existing dead setter)
    is called from the sync cycle, fanned out to every membership
    bound to the persona (one persona owns many), best-effort per
    row — a failed status write never fails the cycle. Semantics =
    connection health: `healthy` + heartbeat when the plan is
    accepted (`mark_synced`, dojo_sync.rs:734) and on the empty-offer
    exit (:568–571); `error` (no heartbeat) on credential refusal at
    ANY stage — the token branch (`persona_token` returns the typed
    `AuthError`; stamp iff `needs_sign_in`, live_session.rs:64–72)
    and `record_plane_failure`'s classifier (`refuses_the_session`,
    dojo_sync.rs:477), which stamps inside the helper so all three
    call sites (:600, :800, :1372) are covered once — a same-cycle
    401/403 after plan acceptance overwrites `healthy` with `error`.
    Transient failures (`CredentialUnreadable`/`Unreachable`, partial
    acceptance, graph partials) write nothing; the last settled
    status stands.
  - DDL comments on `sync_status`/`last_heartbeat_at` rewritten to
    describe the implemented producer (the derived-`stale` reading
    stays a stated future derivation, not claimed here).
- **Verification record.** The audit verdicts above land in the
  change's design.md; #591/#586 cite their tests, #589/#583 cite the
  split commits/paths. #588 filed as its own core issue referencing
  spec 28 before #5 closes.

## Non-goals

- No `stale` derivation from heartbeat age (read-side derivation is
  separate work; the column comment will say so).
- No new compiler configs, no budget value changes.
- No relay-repo or app-side work (#589/#583 belong there).

## Acceptance

- Temp folder gains no `.scip`/`.config.json` files from a compile
  (success or failure path), proven by test.
- `grep finding_classes` over `database/ddl/` + `design.dbml` +
  `crates/` returns nothing after regeneration (historical dumps
  under `database/backup/` excluded — never rewritten);
  `make test-db` green on a rebuilt template.
- A multi-config compile whose configs collectively exceed the budget
  stops at the shared deadline with a named timeout error, proven by
  test.
- `subfolder_tree` output order is identical across runs with
  differently-seeded hash sets, proven by test.
- After a successful sync cycle a membership reads `healthy` with a
  non-NULL `last_heartbeat_at`; after a credential refusal it reads
  `error`; proven by store + engine tests.
