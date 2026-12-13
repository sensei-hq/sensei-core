# Design: dbd-drift-external

## Verified current state (2026-12-13, dbd HEAD 1fb3dca2)

- `crates/dbd-core/src/diff/compare.rs:9` — `diff()` compares TABLES
  and ENUMS only (`diff_tables` + `diff_enums`). Functions,
  procedures and views never enter a `MigrationDiff`.
- `crates/dbd-core/src/reconcile.rs:962` — `plan_reconcile` derives
  the whole plan (added/altered/dropped) from that diff.
- `crates/dbd-core/src/design/reconcile.rs:403` — apply treats
  Function/Procedure/View as an unconditional reapply class
  (`CREATE OR REPLACE` every run), which masks the blindness in
  effect while the plan and report never surface body drift.
- No dbd issue tracks this: searched open issues for
  reconcile/drift/function (2026-12-13); the open reconcile issues
  (#121, #117, #105, #104, #103) are other defects.
- Core pins dbd v0.27.10 (`Cargo.toml`); local dbd HEAD is 3 commits
  past the tag (docs/security only) — no fix to pin.

## Disposition

File the defect in sensei-hq/dbd citing the three sites above and a
reproduction direction (change only a function body: plan stays
empty, report counts a reapply, never an alteration). Close core
#27 pointing at the dbd issue — the burndown's external-tracking
pattern (Batch 10 Wave 8 precedent). When dbd ships the fix, core
takes it by pin bump; no core-side workaround is warranted (core
consumes reconcile through `dbd deploy`/`dbd reconcile` CLIs).

## Depth review

- Observable acceptance: dbd issue URL exists with the three
  citations; core #27 closed with that link; backlog row updated.
- Baseline measured: greps above against dbd HEAD 1fb3dca2 and the
  issue search of 2026-12-13.
- Mutation that must break the verdict: a `diff_functions` (or
  equivalent) appearing in compare.rs, or an existing dbd issue
  covering body drift — either flips this to "already tracked/fixed,
  pin bump only". Neither exists today.
- Blast radius: GitHub issues only; no code, DDL or pin changes.
- Rollback: reopen core #27; the dbd issue remains valid either way.
