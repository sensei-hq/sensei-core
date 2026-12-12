# Design: archive-defect-fixes

Audit evidence is in proposal.md. Fix shapes below were revised after
depth review round 1 (2026-12-12): cancellation-safe cleanup, one
deadline rule including locate, flight-layer plumbing, persona
fan-out for sync_status, and the correct `dbd dbml` regeneration path.

## #592 — drop-guard cleanup in `compile_inner`

The failure that matters is executor abandonment: the task deadline
fires, the future is dropped, and `run()`'s subprocess is killed
(`kill_on_drop(true)`, compiler_session.rs:577) — but the `.scip` and
`.config.json` files it already wrote stay forever. An
inner-block-then-remove shape never runs on drop, so cleanup must be
synchronous in `Drop`: a small guard struct holding both paths,
armed immediately before the config write (compiler_session.rs:492),
whose `Drop` impl calls `std::fs::remove_file` on each (best-effort,
errors ignored). The guard covers write-failure (partial file), run
(:502), read (:503), and parse (:506) uniformly, and lives until the
end of the config iteration. It is armed only after permit acquire
(:463) and compiler resolve (:482) succeed — both precede any file
creation, so no cleanup applies on those exits (stated in spec).

Concurrency: files live in the shared `temp_dir()/sensei-compiler`
(:464) with names = sanitized root + 16-hex fingerprint prefix
(:468–474). Distinct roots can collide after sanitization and
fingerprints can share a prefix, but the `compile()` flight dedup
(:431) means one live compile per (manifest, root) at a time, so a
guard never removes a sibling's live output in practice. Crash/kill
of the whole process still leaks; bounded by identical-name overwrite
on the next run. Accepted.

Seam: the existing `Counting` fake (compiler_session.rs:880–899)
declares one config and always succeeds — it cannot produce the
failure variants. New fakes in the same style:
(1) two-config success, (2) compiler command creates the output then
exits non-zero, (3) compiler command writes garbage bytes (parse
failure). Assertion is race-free: list `sensei-compiler/` entries
with the test's unique sanitized-root prefix before and after;
after must equal before. (The suite runs compiles concurrently —
test at :1946 — so a whole-directory assertion would race.)

## #587 — one deadline, locate included

One rule, everywhere: `compile_packages` records
`deadline = Instant::now() + COMPILE_TIMEOUT` at entry. Every
subprocess `run()` under it — locate (:185), per-project resolve
(:564), compiler configs (:502) — receives
`min(its own timeout, deadline − now)`; an already-exhausted deadline
fails the step with a named-budget error before spawning. This
replaces the earlier "locate exempt" draft: locate runs sequentially
per package, so exempting it lets 30 packages burn the outer budget
before compiling starts.

Plumbing: the deadline is threaded `compile_packages` →
`compile_root` → `compile_inner`, and also through `compile()`'s
global `OnceCell` flight (:431–442): the first caller's deadline
owns the flight; a joiner attaching to an in-flight compile inherits
that flight's deadline and result (joining is dedup, not a new
budget). `project_for` (:163–170) has no enclosing `compile_packages`
call, so it passes a fresh `Instant::now() + COMPILE_TIMEOUT` — its
single-config behaviour is unchanged. Permit wait (:463) and
turn-lock wait (:234) are not themselves bounded by the deadline
(cancelling a permit wait would strand the flight); they are charged
indirectly: the first remaining-time check after acquiring either
sees the elapsed wait and fails fast if the budget is gone.

Seam: `Counting::compile()` (:883) is pure construction — the
observable side effect is its `sh` subprocess appending to a counter
file. Red test: two-config fake + direct in-module `compile_inner`
call with an already-expired deadline (deadline-injection seam):
assert the counter file gains no entry for the second config and the
error names the shared budget. Plus a unit pin on the
remaining-time helper (exhausted → named Err; fresh →
≈COMPILE_TIMEOUT).

## #584 — sibling order

`subfolder_tree` takes a slice (scan_logic.rs:371); within one
process HashSet iteration is stable for the same set, so a
two-call-equality test would pass pre-fix and prove nothing. The red
is sortedness: output is `(depth, path)`-ordered. Fix: sort by
`(components().count(), path)` (tuple key `(usize, PathBuf)`).
Test (:1062): build a tree with several same-depth siblings, assert
the returned order equals the (depth, path) order — red today.

## #582 — sync_status producer: fan-out, three exits, best-effort

Store (`crates/store/src/pg_store/dojo.rs:662`):
`set_dojo_sync_status(id, status, heartbeat: bool)` —
`SET sync_status = $2, last_heartbeat_at = CASE WHEN $3 THEN now()
ELSE last_heartbeat_at END, updated_at = now()` in one UPDATE.
Callers: memberships wrapper (memberships.rs:210) and
dojo_tests.rs:139, both updated here.

Semantics (DDL: "last-known connection health"): healthy means the
dōjō authenticated us and accepted the plan — connection health, not
delivery success. So:

- **Plan success → `healthy` + heartbeat.** Point: `mark_synced`
  (dojo_sync.rs:734), reached when the plan is accepted even if later
  metric/graph push is partial (partial acceptance returns `Ok`,
  :1534; partial graph outcomes :1030–1036 — neither trips the
  refusal classifier, so neither writes status). A credential
  refusal (401/403) at ANY later stage — the push path goes through
  `record_plane_failure` (:1372) — stamps `error`, overwriting the
  same-cycle `healthy`: the dōjō just refused our credential, so
  connection health is `error` whatever the plan said. One rule,
  no stage exemption.
- **Empty offer → `healthy` + heartbeat.** `plan_persona` returns
  `Ok(None)` when nothing is offered (:568–571) — a successful join
  with nothing to push. Without this exit the membership stays
  `authenticating` forever. Also stamps healthy.
- **Credential refusal → `error`, no heartbeat.** Two paths:
  (a) the token branch — `persona_token` (:315–339) currently
  stringifies `AuthError` via `token_failure`, so the `Err(e)` at
  :262–266 holds a `String` and cannot classify. Change
  `persona_token` to return `Result<String, AuthError>` (typed
  source: `live_access_token`, live_session.rs:266; mapped at
  dojo_sync.rs:252); stamp `error` iff
  `AuthError::needs_sign_in` (live_session.rs:64–72).
  `CredentialUnreadable`/`Unreachable` must NOT mark `error`
  (transient/local, last settled status stands).
  (b) the plane-failure classifier `refuses_the_session`
  (dojo_sync.rs:477 — not :466): stamp inside `record_plane_failure`
  (:499–521, pg + persona already in scope), so call sites :600,
  :800, and :1372 are covered by the one wiring.
- **Swallowed join failure (:535): the join step writes nothing.**
  A failed join creates no settled state by itself. If the offer
  then comes back empty (:568–571), the empty-offer stamp still
  runs over the persona's *existing* memberships — the dōjō
  answered, so connection health is `healthy` for rows that exist;
  a persona with zero memberships fans out to nothing. No
  contradiction: join-failure writes no `error`, empty-offer stamps
  `healthy` on whatever rows exist.
- **Fan-out.** `push_planned` (:865–903) receives only the persona
  slot string, and one persona owns many memberships (join loop
  :361; helper `persona_memberships` :761–768 returns
  `"id:tenant_key"` strings). The fan-out parses the UUID from each
  string's prefix (split at the first `:`; skip + warn on malformed)
  since the store setter takes `&Uuid` (dojo.rs:662). Every status
  write fans out to all of the persona's memberships, best-effort
  per row.
- **Best-effort writes.** A failed status UPDATE never fails the
  cycle: warn-log and continue, mirroring `record_plane_failure`'s
  philosophy (:496–518).

DDL comments (`dojo_memberships.ddl:55`): replace NOT IMPLEMENTED /
HAS NO WRITER with the producer description above; keep the sentence
that no read-side `stale` derivation exists yet.

Seams: store test (dojo_tests.rs beside :139) pins heartbeat on/off.
The memberships wrapper (:204) has no DB harness in its file (tests
:347+ are pure) — no new wrapper DB test; it is covered transitively
by the store pin plus the dojo_sync wiring tests asserting row
state. Wiring tests ARE writable: `sync_persona` (:1129) bypasses
tokens, and `StubPlane` patterns exist (:2403, :2489) — plan-success,
empty-offer, and push-refusal cases assert the membership row.
The token-branch path needs a pure classifier unit test
(`needs_sign_in` mapping; pattern at :1662) since tokens cannot be
injected through `sync_persona`.

## #590 — delete orphan staging table; one dbml regen for both DDL edits

Blast radius: `finding_classes` appears only in
`database/ddl/table/staging/finding_classes.ddl` and
`database/design.dbml:2115` (verified over `database/ddl/`,
`design.dbml`, `crates/`; `database/backup/essential/` JSONL dumps
also contain the string and are historical dumps — never rewritten,
excluded from the grep gate).

Regeneration: `dbd dbml` run in `database/` (`make test-template`
runs `dbd deploy`, Makefile:93–99 — wrong tool for this). The dbml
embeds DDL comments verbatim (sync_status note at design.dbml:1431
block), so the #582 comment rewrite also changes design.dbml. One
regen after both DDL edits (3.3 + 4.1); the diff must be exactly:
finding_classes table removal + two comment rewrites.

Honest scope note: a rebuilt-from-scratch template is diff-clean by
construction; existing developer DBs keep the orphan
`staging.finding_classes` table (the project is unreleased — no
snapshots/, no `released: true`). Dropping it from live DBs is a
`dbd reconcile` away whenever someone runs one; this change does not
pretend otherwise.

## Verification record for closed-by-audit items

No code. proposal.md carries the verdicts + file:line; the PR body
repeats them so core #5 can close with pointers. #588 gets its own
issue (spec 28) filed before #5 closes.
