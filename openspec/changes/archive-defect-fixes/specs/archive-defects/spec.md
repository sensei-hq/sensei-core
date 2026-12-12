# archive-defects

Fixes for the still-true pre-split archive defects tracked by core #5:
compiler temp-file cleanup, orphan staging DDL, one shared compile
deadline, deterministic subfolder order, and a sync_status producer.

## Compiler temp cleanup (#592)

**WHEN** a config compile finishes — success, missing output, compiler
failure, parse failure, or the compile future is dropped (executor
abandonment) — **THEN** that config's `.scip` and `.config.json` files
under `temp_dir()/sensei-compiler` are removed (a synchronous drop
guard armed before the config write). **WHEN** removal fails, **THEN**
the compile result is unchanged (best-effort cleanup never fails a
compile). Permit-acquire and compiler-resolve failures precede file
creation, so no cleanup applies on those exits. The merged index is
held in memory, so removal after the read loses nothing.

## Orphan staging DDL (#590)

**THEN** no file under `database/ddl/`, `database/design.dbml`, or
`crates/` names `finding_classes` or `import_finding_classes`, and
`dbd diff` against a rebuilt template DB is clean (historical dumps
under `database/backup/` are out of scope and never rewritten). The
staging table is deleted from DDL, not re-seeded: its seed and
procedure were removed with the relay schemas and no core consumer
exists. Existing developer DBs keep the orphan table until their
next `dbd reconcile` — the project is unreleased, stated plainly.

## One compile deadline (#587)

**WHEN** `compile_packages` runs, **THEN** one 1800s deadline,
recorded at entry, bounds every subprocess it starts — locate,
per-project resolve, and every compiler config across all projects;
each `run()` receives `min(its own timeout, remaining)`. **WHEN** the
deadline is exhausted before a step runs, **THEN** that step fails
before spawning with an error naming the shared budget — never a
fresh 1800s. The deadline threads through `compile()`'s flight
layer: the first caller's deadline owns the flight and joiners
inherit its result; `project_for` (no enclosing `compile_packages`)
uses a fresh deadline. Permit and turn-lock waits are not directly
bounded but are charged indirectly: the first remaining-time check
after acquiring either fails fast if the wait consumed the budget.
The executor's 1800s task budget (`tasks/mod.rs`) and this deadline
are the same value, so a compiler subprocess never outlives the task
that owns it by a fresh per-config budget.

## Deterministic sibling order (#584)

**WHEN** `subfolder_tree` returns sibling subfolders, **THEN** their
order is by path within each depth, identical on every run regardless
of hash-set iteration order. Parents still precede children (depth
is the primary key).

## sync_status producer (#582)

`sync_status` records connection health. **WHEN** the dōjō accepts a
persona's sync plan (`mark_synced`), **THEN** every membership bound
to that persona gets `healthy` with `last_heartbeat_at` stamped in the
same UPDATE — including when the plan offered nothing to push
(empty-offer exit, over whatever memberships exist). **WHEN** the
credential itself is refused at any stage (token branch via
`AuthError::needs_sign_in`; plane failures via the
`refuses_the_session` classifier, stamped inside
`record_plane_failure` so every call site is covered), **THEN** the
persona's memberships get `error` and `last_heartbeat_at` is
unchanged — overwriting a same-cycle `healthy` stamp if the refusal
comes after plan acceptance. **WHEN** a failure is transient
(unreadable credential, unreachable dōjō, partial acceptance, graph
partials), **THEN** no status is written and the last settled status
stands. **WHEN** a status write itself fails, **THEN** the cycle
continues (best-effort, warn-logged) — a heartbeat failure never fails
a successful sync. **WHEN** a membership is first joined, **THEN** it
still starts at `authenticating` until its first cycle settles it; a
swallowed join failure writes nothing. The DDL comments describe this
producer; no read-side `stale` derivation is claimed by this change.

## Verification record (no code change)

- #591 dbd view parse: fixed — views map in
  `crates/indexer/src/lang/sql/facts.rs:72`, import test walks all
  DDL (`dbd_import.rs:242`).
- #586 placement: fixed (mechanism) — `process.rs:371/:555/:709`;
  its residue is the shared deadline above.
- #589 crew FK: superseded — relay DDL left core in `ea1bea36`;
  remaining relay tables use sound keys.
- #583 Playwright kernel: superseded in core — no Playwright harness
  in core; `app/` belongs to the sensei repository
  (`scripts/split/repos.toml:40`).
- #588 common bar: spun out as its own core issue referencing
  `docs/spec/indexer/28-a-common-bar-for-every-language.md`; not
  fixed by this change.
