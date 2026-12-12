# Proposal: baseline-fixes

Two baseline-2026-10-27 remainders, one per surface:

1. **not-watched metric status (core #25)** — below.
2. **typed ambiguous-library error (sensei #44's core half)** —
   `PgStore::library_id_for` refuses a bare name held by two
   ecosystems with an untyped `String` error; every read wrapper
   propagates `String`, so sensei's HTTP handlers can only answer a
   bare 500. The store gains
   `LibraryLookupError::{Db, Ambiguous { name, ecosystems }}`
   (sorted ecosystems, message text unchanged via `Display` +
   `From<LibraryLookupError> for String`), returned by
   `library_id_for` and the five read wrappers. Sensei maps
   `Ambiguous` → 409 (companion change `ambiguous-library-conflict`).

## Why (metric status)

Core #25 (baseline 2026-10-27): `sensei.metric_status` reads
`behind` for repositories under no watch root. Such a repository has
no checkout on this machine being scanned, so no metric can ever
compute for it — but `behind` ("a day-cadence metric whose coverage
stops before yesterday has real work outstanding... a persistent gap
points at a failing group") sends the reader to debug the metric
group. The view's own principle is to state a state, not invent a
reason: an unwatched repository is absent input, like `deactivated`
is a deliberate choice.

The view (`database/ddl/view/sensei/metric_status.ddl`) drives
`reason_code` from a precedence CASE: `not_yet_effective` →
`retired` → `deactivated` → `never_computed` → `no_day_cursor` →
`walked` → `sealed`/`behind`. The `repo` CTE is every
`sensei.repositories` row with no watched check. Watched-ness is
already modeled: `sensei.folders.repository_id` references the
repository, and every folder's `root_id` FK points at
`sensei.folders_to_watch` — a repository with any folder row hangs
under a watch root (root removal cascades folders away).

## What Changes

- `metric_status` view: the `repo` CTE gains
  `exists (select 1 from sensei.folders f where f.repository_id = r.id) as watched`.
  The reason CASE gains, immediately after `deactivated`:
  `when not repo.watched then 'not_watched'`. A repository under a
  watch root of any status (including `paused` — content retained,
  unpausing resumes) counts as watched; the absence version is what
  the reason names. Header precedence docs updated to match.
- Seed: `database/import/staging/reason_codes.jsonl` gains the
  `metric_computation/not_watched` row (precedence 25, between
  `deactivated` 20 and `never_computed` 30; `kind='refusal'` —
  `normal` forbids remedy/actor by CHECK, and absence of input does
  not self-clear) so the vocabulary sensei serves beside status
  rows resolves summary/detail/remedy for the new code with no
  consumer changes. There is no SQL join to `reason_codes` in the
  view; sensei handlers/metrics.rs serves the map (depth review).
- New SQL fixture `database/tests/sensei/metric_status.sql` pinning:
  folderless repository → `not_watched` (even with a settled cursor
  that would otherwise read `behind`); folder-linked repository →
  unchanged precedence (`sealed`/`behind` as before); deactivated
  still outranks `not_watched`.

## Non-goals

- No `paused`-root distinction (paused counts as watched).
- No app label changes: sensei metrics handlers pass `reason_code`
  and joined summary through; no exhaustive match on the code
  exists in Rust or app code (verified 2026-12-12).
- No change to `behind` semantics for watched repositories.

## Acceptance

- Fixture green under `make test-db`; `make test-template` rebuilt
  on the new DDL fingerprint; `dbd diff` clean.
- A folderless repository with an old cursor reads `not_watched`,
  not `behind`; deleting its folder (root removal cascade) flips it
  on the next read with no engine involvement.
- The seeded `not_watched` reason row resolves through the
  vocabulary map sensei serves beside status rows (summary/remedy
  non-null — `kind='refusal'` carries remedy+actor by CHECK).
