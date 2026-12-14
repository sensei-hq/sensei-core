# Tasks: baseline-fixes

Baselines (2026-12-12): `make test-db` = 90 files passed on current
DDL. Zero-errors: red fixture commit, then green commit; gates green
before PR.

## 1. Red: SQL fixture

- [ ] 1.1 Add `database/tests/sensei/metric_status.sql` (house
  fixture shape): watch root + folder-linked repo (old watermark →
  `behind` today) + folderless repo (old watermark) + folderless
  repo with deactivation + folderless repo with no watermark.
  Assert final reason_codes (`behind`, `not_watched`,
  `deactivated`, `not_watched`) and that the seeded `not_watched`
  reason row resolves with a summary. DB-state independence (house
  pattern, mirror assistant_catalogue.sql:21-33): the fixture
  `\copy`-loads `reason_codes.jsonl` → `staging.reason_codes` →
  `call staging.import_reason_codes()` inside its transaction, and
  inserts its OWN metric row (10 NOT NULLs; shape at sensei
  routes.rs:2514-2523) with watermark `metric_group = task_name`
  (view join metric_status.ddl:178-179) — a catalogue metric risks
  `effective_from > current_date` masking every pin. Red loop:
  `database/tests/run.sh --apply sensei <metric_status.ddl> <fixture>`
  → red (folderless rows read `behind`/`never_computed`; no reason row).

## 2. Green: view + seed

- [ ] 2.1 `metric_status.ddl`: `repo` CTE gains the `watched`
  EXISTS over `sensei.folders`; CASE gains the `not_watched` branch
  after `deactivated`; header precedence comment updated (incl.
  paused-counts-as-watched sentence). Column order unchanged.
- [ ] 2.2 `reason_codes.jsonl`: add `not_watched` row (precedence
  25, kind `refusal` — CHECK requires remedy/actor NULL for
  `normal`; summary/detail/remedy+actor in house voice).
- [ ] 2.3 Fixture green. `make test-template`, `make test-db`,
  `make check-ddl-comments check-no-fabrication check-sql-in-layer`
  green; `dbd diff` clean. No design.dbml regeneration: it holds
  tables only, 0 views (depth review) — the JSONL edit bumps the
  template fingerprint on its own.

## 3. Red: library lookup error (sensei #44 core half)

- [ ] 3.1 Store test (libraries_tests.rs beside :672): ambiguous bare
  name → `LibraryLookupError::Ambiguous` with sorted ecosystems;
  Display equals today's message; qualified `eco:name` and
  single-ecosystem names resolve as before; `String::from` round-trip
  text-identical. Run → red (enum absent).
- [ ] 3.2 Green: add enum (derives Debug/Clone/PartialEq/Eq) +
  Display + From<String> both ways; `pub use library::LibraryLookupError`
  in pg_store/mod.rs; `library_id_for` + five wrappers + private
  helper `list_library_capabilities` (:891) return it. Conversion
  sites: 7 map_err (:92, :149, :168, :201, :229, :920, :959), 2
  ok_or_else (:183, :188), 2 current_library_version `?` (:899, :937
  via From<String>), resolver's 4 map_err(fail) → Db (:764, :777,
  :798, :808). Engine test callers (repo_scan.rs:1527-1530,
  discover_library.rs:150-172) use unwrap — Debug derive covers
  them; only libraries_tests.rs:672-676 asserts message text.
  Run 3.1 + full store suite green.

## 4. Gates, PR, release

- [ ] 4.1 `make test-fast` (core) green.
- [ ] 4.2 PR core develop → merge; `make release-core v=0.29.9`;
  close core #25 citing fixture + precedence record (sensei #44
  closes with the companion sensei release).
