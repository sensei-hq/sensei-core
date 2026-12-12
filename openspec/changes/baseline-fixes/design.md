# Design: baseline-fixes

## Library lookup error (core half of sensei #44)

`library_id_for` (library.rs:~756) today: `Result<Option<Uuid>, String>`;
ambiguous → `Err(format!("'{name}' is a library in {} — name one, as {}:{name}", …))`.

New pub enum in `pg_store::library` (re-exported from `pg_store`):

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryLookupError {
    Db(String),
    Ambiguous { name: String, ecosystems: Vec<String> },
}
impl Display for LibraryLookupError { /* Ambiguous: today's exact message; Db: inner */ }
impl From<LibraryLookupError> for String { /* to_string() */ }
impl From<String> for LibraryLookupError { /* Db(s) — for wrappers' String-typed sub-calls */ }
```
Plus `pub use library::LibraryLookupError;` in `pg_store/mod.rs`
(the `library` module is private there, :586; sensei names
`pg_store::LibraryLookupError`). Debug is required by ~15 `unwrap()`
test sites; PartialEq by the variant assertion.

- `library_id_for` → `Result<Option<Uuid>, LibraryLookupError>`: sqlx
  failures map to `Db(fail(e))` (same text as today's closure);
  ambiguous branch sorts ecosystems, constructs `Ambiguous`.
- The five wrappers (`get_library_pages` :61, `get_library_docs`
  :123, `list_library_skills` :878, `get_library_skill` :929,
  `list_library_agents` :966) plus their private shared helper
  `list_library_capabilities` (:891, behind skills/agents) change
  error type to `LibraryLookupError`. Conversion sites (enumerated
  by depth review): 7 `map_err` (pages :92; docs :149/:168/:201/:229;
  helper :920; skill :959), 2 non-DB `ok_or_else` (docs :183/:188 →
  `Db(...)`), 2 `?` on `current_library_version` (helper :899,
  skill :937 — that fn returns `String`, covered by the
  `From<String>` impl). `library_id_for`'s own 4 `map_err(fail)`
  sites (:764/:777/:798/:808) → `Db(fail(e))`. Message texts
  unchanged everywhere.
- Callers that only propagate/log (engine tests, internal `?` into
  `String` contexts) convert via `String::from(e)` / `.map_err(String::from)?`
  — mechanical, message-identical. Test at libraries_tests.rs:672
  updates to match the enum variant (message asserted via Display).
- Sensei consumers (handlers, MCP-if-direct) are the companion
  change's scope; they pin this release.

Rejected alternative: a separate `library_ambiguity()` probe called
by handlers after a `String` error — two round trips on the error
path and a second source of truth for the message. The enum is one
type, one resolver, message in one place.

## Metric status (core #25)

## The watched test

` sensei.folders.root_id` FK → `sensei.folders_to_watch(id)` and
`folders.repository_id` → `sensei.repositories(id)`. A repository is
watched iff a folder row names it — the FK chain guarantees that
folder hangs under a watch root, and root deletion cascades folders
away, so the test stays true with no maintenance. Path-prefix
matching against `folders_to_watch.path` is deliberately NOT used:
`abs_path` uniqueness and the FK already encode membership, and
string-prefix tests break on symlinks/case/sibling prefixes
(`/work/foo` vs `/work/foobar`).

`paused` roots count as watched: their folders and content are
retained and unpausing resumes computation — `behind` after a pause
is honest (work really is outstanding), whereas no-root-at-all can
never compute. Stated in the view header comment.

## Precedence placement

New CASE branch after `deactivated`, before `never_computed`:

```
when d.metric_key is not null then 'deactivated'
when not repo.watched         then 'not_watched'
when w.repository_id is null and c.metric_id is null then 'never_computed'
```

Rationale: `deactivated` (deliberate tenant choice) stays the most
informative reason when both hold — unwatching changes nothing
while every tenant has it off. `not_watched` outranks coverage
states because absence of input makes every coverage reading
meaningless. Registry lifecycle (`not_yet_effective`, `retired`)
still outranks both: they are facts about the metric, not the repo.

Seed precedence mirrors CASE order, house numbering: 10
not_yet_effective, 11 retired, 20 deactivated, **25 not_watched**
(new), 30 never_computed, 35 no_day_cursor, 40 walked, 50 sealed,
60 behind.

## Consumers

- There is no SQL join to `reason_codes` in the view (depth-review
  correction): sensei serves a vocabulary map beside the rows
  (`handlers/metrics.rs:56-63`, `:132-144`; core selects plain
  `String`). The seed row is what makes summary/detail/remedy
  resolve for the new code — no consumer code changes. Seed
  `kind='refusal'` (actor `user`, remedy = add a watch root):
  `reason_codes_normal_is_silent` requires remedy/actor NULL for
  `normal`, and absence of input does not self-clear.
- No exhaustive `reason_code` match exists in core Rust, sensei
  Rust, or the sensei app (verified by grep 2026-12-12: `behind`
  appears only in DDL/seed/comments). New value is additive.
- `metric_status` healthy-count aggregations group by code; a new
  group appears in summaries — additive, desired.

## Fixture

`database/tests/sensei/metric_status.sql` in the house fixture shape
(run by `database/tests/run.sh`, red loop `--apply sensei <ddl> <test>`;
assertions raise on mismatch — mirror `assistant_catalogue.sql`
conventions):

- Fixture rows (unique keys, rolled back or cleaned): one watch
  root; one folder-linked repository (watched) with a day-cadence
  metric whose watermark is old → still `behind`; one folderless
  repository with the same old watermark → `not_watched`; folderless
  + deactivation row → `deactivated` (precedence pin); folderless
  with NO watermark → `not_watched` (outranks never_computed).
- Assert the seeded reason row resolves (join produces summary).

Red first: fixture against current view fails on the folderless
rows (`behind`/`never_computed` instead of `not_watched`).

## Rollout

DDL-only change: `make test-template` (fingerprint), `make test-db`,
`make check-ddl-comments`. Existing DBs pick the new view via
`dbd reconcile`/`deploy` as usual — `create or replace view` keeps
column order (only the CASE expression changes; `watched` stays
inside the CTE, not a new output column, so no column-order issue).
