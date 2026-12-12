# metric-status

One row per (repository × metric) stating whether it should compute,
how far it got, and why it is not current (`reason_code`, domain
`metric_computation` in `sensei.reason_codes`).

## Not watched

**WHEN** a repository has no folder under any watch root (no
`sensei.folders` row names it) and the metric is neither
not-yet-effective, retired, nor deactivated, **THEN** `reason_code`
is `not_watched` — regardless of watermark or values: absent input
outranks every coverage state, including `never_computed` and
`behind`. **WHEN** the metric is deactivated for the repository,
**THEN** `deactivated` still wins over `not_watched` (deliberate
choice is the more informative reason). **WHEN** a repository gains
a folder under a watch root, **THEN** its rows fall back to the
coverage states (`sealed`/`behind`/…) on the next read, with no
engine involvement. A repository under a `paused` watch root counts
as watched.

## Precedence (unchanged otherwise)

`not_yet_effective` → `retired` → `deactivated` → `not_watched` →
`never_computed` → `no_day_cursor` → `walked` → `sealed`/`behind`.
The `not_watched` reason row is seeded in
`database/import/staging/reason_codes.jsonl` at precedence 25
(`kind='refusal'`) so summary/detail/remedy resolve through the
vocabulary map sensei serves beside status rows (no SQL join).
