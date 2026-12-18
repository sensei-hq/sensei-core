---
name: Ticket phase inference
status: designed
date: 2026-12-14
analysis: docs/analysis/2026-12-14-ticket-phase-inference.md
parent:
  - docs/spec/daemon/tracker-sdlc-metrics.md (S2 signals, S6 ticket figures, S8 screen, S9 write-back)
amends:
  - docs/spec/daemon/tracker-sdlc-metrics.md (S2, S6, S8, S9: one-line references)
  - docs/blueprints/2026-11-10-ticket-sdd-framework.md (B9: the phase-figure version guard)
  - docs/spec/daemon/tracker-metrics-writeback.md (header key count)
  - docs/spec/screen/workspace-tickets.md (SDLC rows, done gate 9)
  - docs/spec/screen/workspace-integrations.md (metric count)
---

# Ticket phase inference

## Purpose

Split each tracker ticket's worked time into four sequential phases (**analyze, plan,
execute, review**), inferred from its linked sessions' hook events. No `update_phase` call
or other agent cooperation is needed, so the split works the same for sensei commands
(both the `sensei` and `sensei-muse` plugins), an SDD framework (OpenSpec, Spec Kit), or
none. The figures are served with the ticket's SDLC figures, shown on the Tickets screen
with the evidence behind them, and can be mapped for tracker write-back.

Decisions D1–D9 are the analysis's. This spec resolves the design as P1–P9.

## Overrides

| Source says | Now | Why |
|---|---|---|
| analysis §4 "Monotone": a boundary earlier than the one before it is raised to it | each boundary is **capped by the next phase's** boundary (P4) | forward raising would push execute later to meet a late plan marker; the analysis's own examples need the backward cap |
| analysis D8: `phase_marker.ref` holds only the phase name | `ref` holds `<phase>:<entry name>`, where the entry name comes from the stage table, never from prompt text | the Tickets screen must name the evidence (D7); a catalogued name reveals no command text, which was D8's intent |
| parent S6 / blueprint B9: a version-stale session counts as current, so a backfill blanks no figure | holds for every existing figure. The **four phase figures** read `not_derived` while any linked session's mark is not at `DERIVE_VERSION` 4 (`version_current` false, P6) | phase signals don't exist in a v3 or older derivation. Counting it would report "plan 0, skipped", a fabricated value that write-back would send to the tracker |
| analysis D2 / §4: a plan marker sets the plan boundary whenever one exists; the first `spec_edit` only when none does | plan starts at the **earlier** of the first plan marker and the first `spec_edit`, the same rule the analysis already gives execute; a marker wins a tie (P3) | one rule for both phases. A spec file written by hand before the framework command is planning, and starting plan at the later command would count it as analysis |
| analysis §4 null table: plan and execute null `not_started`; review null `not_submitted` | plan and execute null **`phase_not_reached`** (a new code); review null with **`submitted_at`'s reason** (P5) | the parent's `not_started` means "no code file edited", which doesn't describe an unreached plan. Review mirrors `submitted_at`, so the two never disagree on one ticket |
| analysis §Stage markers: a skill matches on its name after any `plugin:` prefix | a skill matches when it **equals** the entry or **ends with `:` + the entry** (P2) | the entries themselves carry colons (`sensei:plan`, `openspec:proposal`, `opsx:apply`); stripping the prefix would turn `sensei:plan` into `plan` and match none of them. `framework.rs`'s `rsplit(':')` rule is right for framework detection and wrong here |
| analysis §4 `spec_edit`: `docs/plans/`, `docs/spec/`, `docs/blueprints/` relative to the repository | those three plus `docs/plan/`, matched **at any path segment** (P1). Numbered `specs/NNN-*/` folders are **not** matched | `derive_signals` has no repository root. `docs/plan/` is where the sensei planner writes. Numbered folders are left out for the reason blueprint `2026-11-10-ticket-sdd-framework.md` gives (they would catch `tests/specs/001-login/`); Spec Kit's planning is marked by its commands instead |

## Resolved design

### P1 · Two new signal kinds (derivation, parent S2)

`sensei.session_signal_kind` gains two values, appended: `phase_marker` and `spec_edit`.
The change lands in `database/ddl/enum/sensei/session_signal_kind.ddl`, the enum in
`database/design.dbml`, `SignalKind` (variants, `as_str`, `parse`), and the `ref` column
comment in `database/ddl/table/activity/session_signals.ddl` and its `design.dbml` note
(`phase_marker: <phase>:<entry name>`). The enum file's comment on `code_edit` currently
says "(not docs/spec)", which is wrong (C9). It becomes "an edit of a code file (by type;
not a doc file, nor under an agent or SDD framework folder)", and `spec_edit` gets its own
comment. `derive_signals`
(`crates/model/src/model/sdlc/signals.rs`) emits both kinds from the events it already
reads. The projection (`session_events_for_signals`) already carries `prompt` and `skill`
and does not change.

An existing database gains both values from the daemon's `deploy_to`, whose reconcile
appends a value to an existing enum with `ALTER TYPE … ADD VALUE`, a non-destructive plan
(C42). There is **no `apply/before` hook**: with one, the upgrade fails, because the
reconcile plans the `ADD VALUE` before the hook runs and then finds the label already there
(C44). Done gate 14 names the test that proves the upgrade.

**`phase_marker`.** Emitted for:

- a **Skill event** whose `skill` matches a stage-table entry (P2). A `PreToolUse` and its
  `PostToolUse` share a `tool_use_id`, and they mark once, at the earlier event. A Skill
  event with no `tool_use_id` marks on its own: older captures hold only the
  `PostToolUse` (10 such events locally, before 2026-11-06).
- a **`UserPromptSubmit`** whose typed command (`framework::typed_command`, made
  `pub(crate)`) matches a stage-table entry.

`at` is the event's `ts`. `ref` is `<phase>:<entry name>`, e.g. `plan:openspec-ff-change`
or `execute:/opsx:apply`.

**`spec_edit`.** A completed edit (`PostToolUse` of an `EDIT_TOOLS` tool with a `path`)
where `!is_code(path)` and the path is in a plan folder. A path is in a plan folder when
one of these holds:

- it is under a framework's folder (`framework::in_framework_dir`);
- it holds `docs/plan/`, `docs/plans/`, `docs/spec/` or `docs/blueprints/` at a segment
  boundary (`framework::under`, made `pub(crate)`).

Numbered Spec Kit folders (`specs/<n>-…/`) are deliberately **not** plan folders here.
Without a repository root they would also catch `tests/specs/001-login/`, which is why the
SDD-framework blueprint keeps them out of `is_code`. Spec Kit planning is marked by its
commands (P2).

`at` is the event's `ts`, and `ref` is empty. Folder names match at any path segment, with
the repository root not considered, as `is_code` already does for framework `paths`.
`derive_signals` has no repository root, and a plan folder outside the repository is not
worth a signature change. Requiring `!is_code` keeps `spec_edit` and
`code_edit` disjoint, because `is_code` treats a non-doc file under `docs/` as code (C9).

`DERIVE_VERSION` goes from 3 to 4. (The slice was designed against 2 → 3; develop then
shipped 3 for core#31 in `core-v0.29.42`, so a session derived at 3 has no phase markers
and must be derived again.) The pin test `the_code_rule_is_the_derive_version_s`
asserts the literal version, so it is **updated** to 4 (C22). A new test,
`the_stage_table_is_the_derive_version_s`, records the stage table's entries next to the
version the same way, so a table edit without a bump fails.

### P2 · The stage table

A new file, `crates/model/src/model/sdlc/stages.rs`, holds `STAGE_MARKERS: &[StageMarker]`,
`StageMarker { phase: Phase, skills: &[&str], prompts: &[&str] }`, and `Phase { Plan,
Execute }`.

A **skill** matches an entry when it equals the entry or ends with `:` + the entry (a
plugin prefix). A **typed command** matches when it equals the entry, compared
case-insensitively. Both are exact on the full name, so `sensei:plan` does not match
`sensei:planner` (C27).

| Phase | Skills | Typed commands |
|---|---|---|
| Plan | `openspec-propose`, `openspec-new-change`, `openspec-ff-change`, `openspec-continue-change`, `openspec-update-change`, `opsx:propose`, `opsx:new`, `opsx:ff`, `opsx:continue`, `opsx:update`, `openspec:proposal`, `speckit-specify`, `speckit.specify`, `speckit-plan`, `speckit.plan`, `speckit-tasks`, `speckit.tasks`, `sensei:blueprint`, `sensei:plan`, `sensei:design`, `sensei:planner` | `/opsx:propose`, `/opsx:new`, `/opsx:ff`, `/opsx:continue`, `/opsx:update`, `/openspec:proposal`, `/openspec-propose`, `/openspec-new-change`, `/openspec-ff-change`, `/openspec-continue-change`, `/openspec-update-change`, `/speckit.specify`, `/speckit-specify`, `/speckit.plan`, `/speckit-plan`, `/speckit.tasks`, `/speckit-tasks`, `/sensei:blueprint`, `/sensei:plan`, `/sensei:design`, `/sensei-blueprint`, `/sensei-plan`, `/sensei-design` |
| Execute | `openspec-apply-change`, `opsx:apply`, `openspec:apply`, `speckit-implement`, `speckit.implement`, `sensei:build`, `sensei:builder` | `/opsx:apply`, `/openspec:apply`, `/openspec-apply-change`, `/speckit.implement`, `/speckit-implement`, `/sensei:build`, `/sensei-build` |

`sensei:planner` and `sensei:builder` are the plugin's planning and plan-driving skills (C26).
A command file run through the Skill tool is reported as `<namespace>:<command>`: Skill
`sensei:design` occurs although the plugin has only `commands/design.md` (C40). So OpenSpec
1.x's `.claude/commands/opsx/*.md` appear as `opsx:ff`, `opsx:apply`, …, and OpenSpec
0.x's `commands/openspec/proposal.md` as `openspec:proposal` (C33). `openspec-update-change`
(`/opsx:update`) revises a change's planning artifacts and never edits code; it is in
OpenSpec's default profile from later 1.x releases (C41). `/sensei-*` are the `sensei-muse` plugin's flat
command names for the same commands (C28). How `sensei-muse` reports a Skill call is
unrecorded (no local events), so its skills are not in the table. A recorded muse session
is a named follow-up.
Nothing else is a marker. That covers explore, clarify, analyze, verify, archive, review,
validate, checkpoint, Kiro and BMAD (D6).

### P3 · Boundary candidates (`engine/src/sdlc/ticket.rs`, after `submitted_at`)

Computed over the ticket's ordered non-slice signals (`(at, session index, position)`) and
its slice union (`union_slices`).

| Boundary | Candidate | Evidence |
|---|---|---|
| analyze `A` | `union[0].start` | `slice` |
| plan `P` | the earlier of the first plan `phase_marker` and the first `spec_edit`; on a tie, the marker | the marker's entry name, or `spec_edit` |
| execute `E` | the earlier of the first execute `phase_marker` and the first `code_edit`; on a tie, the marker | the entry name, or `code_edit` |
| review `R` | `submitted_at`, as defined by the parent (the first PR, else push, at or after the first `code_edit`) | `pr_created` when `submitted_via = "pr"`, `pushed` when `"push"` (an explicit map, C21) |
| end `Z` | `union.last().end` | — |

A marker sets a boundary even when inference would set it later. Inference sets it when
no marker comes first (D2). Every candidate starts with source `marker` or `inferred`.

An execute marker can start `E` before any code edit, or with none at all. Execute minutes
can then be positive while `work_started_at` is null `not_started`. That is intended: the
marker says execution began, and `work_started_at` keeps its parent meaning, the first code
edit.

### P4 · Capping

Working backwards, each boundary is capped by the next phase's: `E := min(E, R)`, then
`P := min(P, E)`. Each cap applies only when the later boundary exists. A boundary the cap
moves takes the later boundary's time and source `clamped`, and **keeps its own evidence**
(e.g. `/sensei:plan`). So plan evidence that first appears after execution began means
planning was skipped: plan is 0, and its boundary shows what came late. `E ≤ R` always
holds, because `R ≥` the first `code_edit` `≥ E` (C7). The cap on `E` is a guard.

### P5 · Minutes, nulls and zeros

Windows are half-open and partition `[A, Z]`: analyze `[A, P′)`, plan `[P, E′)`, execute
`[E, R′)`, review `[R, Z]`. `X′` is the next boundary that exists, else `Z`.

`ms(w) = Σ over union intervals u of max(0, min(u.end, w.end) − max(u.start, w.start))`

Minutes are `ms / 60_000`, unrounded like every SDLC figure.

| Ticket state | analyze | plan | execute | review |
|---|---|---|---|---|
| `no_sessions`, or a session still waiting (`not_derived`) | parent's reason, via `SIGNAL_FIGURES` | same | same | same |
| a linked session's mark not at `DERIVE_VERSION` (`version_current` false, P6) | `not_derived` | `not_derived` | `not_derived` | `not_derived` |
| a session failed (`derivation_failed`), none waiting or stale | `derivation_failed` | same | same | same |
| union empty | `no_activity` | `no_activity` | `no_activity` | `no_activity` |
| no `P`, no `E` | all worked time | null `phase_not_reached` | null `phase_not_reached` | null, `submitted_at`'s reason |
| `P`, no `E` | `[A, P)` | `[P, Z]` | null `phase_not_reached` | null, `submitted_at`'s reason |
| no `P`, `E` | `[A, E)` | **0** | `[E, R′)` | `[R, Z]`, else null with `submitted_at`'s reason |
| `P` and `E` | `[A, P)` | `[P, E)`, 0 when clamped | `[E, R′)` | `[R, Z]`, else null with `submitted_at`'s reason |

"`submitted_at`'s reason" is the parent's: `not_started` when there is no code edit, else
`not_submitted` (`ticket.rs:365`). Review and submission therefore never disagree on one
ticket. Plan is 0, not null, when execution began without plan evidence: the stream shows
the ticket moved past planning. That is a fact, not a masked failure. Every null has a
reason.

The rows are in precedence order, and the first that applies wins. A version-stale session
counts as waiting, so it outranks a failed one, as parent S9 A9 ranks waiting above failed.

**Invariant**, exact on integer milliseconds, **only in the last four rows** (where the
phases are computed): `analyze_ms + plan_ms + execute_ms + review_ms = worked_ms` over the
non-null terms. There, a null term's window is empty. In the rows above, the four phases
are null while `worked_minutes` may still have a value.

### P6 · Served shape (`TicketSdlc`) and the version guard

New fields on `TicketSdlc`:

- `analyze_minutes`, `plan_minutes`, `execute_minutes`, `review_minutes`: `Option<f64>`,
  added to `SIGNAL_FIGURES`.
- `phase_boundaries: Vec<PhaseBoundary>`, in phase order. A boundary that does not exist is
  omitted, and the list is empty when the phases are null. `PhaseBoundary { phase:
  "analyze" | "plan" | "execute" | "review", at: RFC 3339 (the existing `rfc3339`
  serializer), source: "marker" | "inferred" | "clamped", evidence: String }`. `evidence` is
  a stage-table entry name or one of `slice`, `spec_edit`, `code_edit`, `pr_created`,
  `pushed`, for any source.
- `Numerators` gains `analyze_ms`, `plan_ms`, `execute_ms` and `review_ms`. It has no
  serde derive, and `TicketSdlc.numerators` is `#[serde(skip)]`, so none is served. Tests
  assert the invariant on them. `engine/dojo/delivery.rs` is unchanged; its explicit wire
  list keeps them local.

**Version guard.** `SessionSignals` gains `version_current: bool`. `session_signals_for`
fills it as `mark.derive_version = DERIVE_VERSION` (false with no mark). Equality, not `>=`:
the pass re-derives any mark whose version differs (`<>`), so after a downgrade a newer
mark is stale too, and its phase figures wait rather than mix two stage tables. The doc
comments of `SessionSignals` and `session_signals_for`, which say `derive_version` does not
enter the read, gain the phase-figure exception. Its existing `current` stays as is,
so every existing figure keeps the parent's no-blanking rule (B9). When any linked session
has `version_current == false`, the four phase keys get reason `not_derived` and
`phase_boundaries` is empty. The parent's blocked reasons still come first, except that
`not_derived` from a stale version outranks `derivation_failed` (P5). So the stale check is
applied in `compute()` after the blocked early return fills `SIGNAL_FIGURES` (overwriting
the four phase keys there too), and after `from_signals` on the unblocked path. Write-back's existing
`awaits_derivation` then holds **the whole ticket** for that pass whenever a phase key is
mapped (`writeback.rs:747`, parent S9). No fabricated phase value is written, and the
ticket's other mapped fields resume once its sessions reach version 4. That pause is the
backfill's only visible cost, and it falls only on trackers that map a phase key.

`PhaseBoundary.at` is an `i64` serialized as RFC 3339. The existing `rfc3339` serializer
takes `&Option<i64>`, so the field uses a small `Some(..)` wrapper or a non-optional
sibling of that serializer.

The shell's ticket detail endpoint (`GET /api/workspaces/{id}/tracker-tasks/{key}`,
`get_tracker_task` in `crates/senseid/src/api/handlers/trackers.rs`) already serialises
`TicketSdlc` whole as `sdlc`, and each session's `links[].source` under `sessions`. It
needs no code change (C11, C12).

### P7 · Data: reason code and write-back metrics

- `database/import/staging/reason_codes.jsonl` gets one new row:
  `{"domain": "sdlc_metrics", "code": "phase_not_reached", "kind": "normal", "precedence":
  40, "summary": "Not reached yet", "detail": "The linked sessions show no work in this
  phase or a later one yet.", "modified_at": "2026-12-14"}`. Precedence 40 is the first
  free value; 10–39 are taken (C24).
- `sensei.tracker_metric` gains `analyze_minutes`, `plan_minutes`, `execute_minutes` and
  `review_minutes`, **appended after `cost_per_prompt_cycle`**. The DDL's section comment
  cites this spec. As with P1's enum, there is **no `apply/before` hook**: the reconcile
  appends the values, and a hook fails the upgrade (C44; `database/design.yaml`'s comment
  saying otherwise is wrong and is sensei-core#33's to fix). `deploy_upgrade` gains a
  `tracker_metric` test on the 34 previous labels, run by hand. The same values go into the `design.dbml` enum and `TrackerMetric`
  (enum, `ALL` 34 → 38, `as_str`; `parse` and the label test derive from `ALL` and need no
  edit), with values via
  `mins(...)` like `worked_minutes`. No database test enumerates the type (C25). Nothing
  is mapped by default (D5).
- The label list has two more consumers: `scripts/jira-create-sensei-fields.py`, whose
  self-test counts the metrics (34 → 38), and the `check-jira-fields-script` target in
  `make test-fast` (the core's pre-commit hook), which requires the enum and the shell's
  `METRICS` (in the checkout beside the core) to hold the same labels. So the shell's
  `METRICS` append and its two count literals (P8) land on the shell's feature branch
  **before** the core's enum commit, not after the release; the core commit is made with
  that branch checked out beside it (C46).
- Counts in other specs change from **21 SDLC keys and 34 metrics** to **25 and 38**:
  parent S8 ("gains the 21 S9 keys"), the `tracker-metrics-writeback.md` header, and
  `docs/spec/screen/workspace-integrations.md` ("the 21 SDLC metrics"). Parent S9 adds the
  four keys by a one-line reference to this spec.

### P8 · Tickets screen (shell) and its spec

- `app/src/lib/types.ts`: `TicketSdlc` gains the four figures and `phase_boundaries`
  (`PhaseBoundary` type), and `TrackerMetric` gains the four values. The ticket session
  link's `source` union (`'branch' | 'prompt' | 'commit'`) gains `'fetch'`, which the core
  writes (`LinkSource::Fetch`) but the type lacks (C34).
- `app/src/lib/tracker-fixtures.ts`: `ticketSdlc()` and `TICKET_KEYS` gain the new keys.
- `app/src/lib/sdlc-figures.ts`:
  - `SdlcRow['id']` gains `'phases'`, and the doc comment lists five rows.
  - `ticketSdlcRows(s, words, links)` gains `links: Record<string, number>`: the count of
    each link source across the ticket's sessions, with duplicates included. The caller,
    the `ticketSdlc` getter in `tickets-state.svelte.ts`, builds it from
    `ticket.sessions[].links[].source`.
  - The new row `{ id: 'phases', label: 'Phases' }` sits after `timing`. It has the
    figures `analyze`, `plan`, `execute (worked)` and `review (after submission)`, each
    `minutesText`.
  - The `timing` row's `execution_hours` label becomes `execution time (wall)`.
  - The Phases row's `note` is the evidence line. It has one clause per entry of
    `phase_boundaries` except analyze, joined by ` · `, then `links: ` + each source as
    `<n> <source>` in the order `branch`, `prompt`, `fetch`, `commit`, joined by `, `,
    skipping zeros. Counts are links, not sessions: a session linked by both branch and
    prompt counts once under each.
    It is null when `phase_boundaries` is empty.

| source | clause |
|---|---|
| marker | `<phase> from <entry> <time>` |
| inferred | `<phase> from <phrase> <time>` |
| clamped | `<phase> skipped (<entry or phrase> came after <next phase> began)` |

| evidence | phrase |
|---|---|
| `spec_edit` | `first spec edit` |
| `code_edit` | `first code edit` |
| `pr_created` | `the PR` |
| `pushed` | `the first push` |

  `<time>` is local `HH:mm`, prefixed `d MMM ` when it is not on the same local day as `A`.
  Example: `plan from openspec-ff-change 12:34 · execute from /openspec-apply-change 16:22 ·
  links: 1 prompt`.
- `app/src/routes/(workspace)/workspace/[id]/integrations/integrations-state.svelte.ts`
  `METRICS` appends `Analyze (minutes)`, `Plan (minutes)`, `Execute (minutes)` and `Review
  after submission (minutes)` in enum order. Its spec's two `34` literals
  (`integrations-state.spec.svelte.ts:859, 861`) become 38.
- `TicketsScreen.spec.svelte.ts` updates its row-list assertion to include `phases`.
- In the **core** repository (the shell has no `docs/spec`),
  `docs/spec/screen/workspace-tickets.md` changes as follows:
  - the SDLC rows become five, `cost|defects|timing|phases|rework`, with a Phases bullet;
  - the Timing bullet's label changes;
  - done gate 9 gets the Phases row and the evidence note for a fixture, including a
    clamped clause;
  - the wrong gate gains: "the Phases row shows four numbers with no evidence note".
- The figures sit behind the ticket detail's existing local-caller guard. There is no new
  endpoint, no rollup and no dōjō field.

### P9 · Parent amendments (one line each)

`tracker-sdlc-metrics.md`:

- **S2:** the kind list gains `phase_marker` and `spec_edit`, defined in this spec's P1;
  the `ref` row gains `phase_marker`: `<phase>:<entry name>` (`spec_edit`: empty); the
  signal-rule table gains one row for each, pointing at P1; the projection sentence says
  `prompt` and `skill` also drive phase markers and `tool_use_id` dedupes Skill calls.
  S6's "Derivation must be current" (`derive_version` does not enter it) gains the
  phase-figure exception (P6).
- **Blueprint B9** (`2026-11-10-ticket-sdd-framework.md`): "a version-stale mark still
  counts as current" gains the same exception.
- **S6:** the ticket figures gain the four phase minutes and `phase_boundaries` (P5, P6),
  with the version-guard override.
- **S8:** the Phases row (P8).
- **S9:** the four mappable keys (P7).

### Not changed

`update_phase`, the run-event bridge, `framework::SIGNATURES` and framework detection,
`is_code`, the event projection, every existing figure's definition and its no-blanking
rule, the shell's ticket detail handler, and `engine/dojo/delivery.rs` (apart from its test's
exhaustive `SessionSignals` literal, which gains `version_current: true`).

## Order of work

Core, on `feature/ticket-phase-inference`:

1. stage table and signals (P1, P2);
2. version guard and phase figures (P3–P6);
3. reason code and write-back metrics (P7), with the shell's `METRICS` append and its two
   count literals committed first on the shell's feature branch (C46);
4. spec amendments: P9, P7's count changes, and P8's `workspace-tickets.md` and
   `workspace-integrations.md` edits. Every spec lives in the core.

Then the core release and tag, which is human-gated (`make release-core`). Then the
shell, on that branch: the pin bump and `make test-template`, then the screen (P8).

## Done gate

Each statement is checked by a named test. Fixture 3 is a recorded, anonymised event stream;
fixtures 4–9 are signal sequences (their derivation from events is gate 1's), so gates 4–6
name the signals the events would derive. The
build step records the §2 OpenSpec session's events into
`crates/engine/tests/fixtures/sdlc/openspec-ticket.jsonl`, generated by
`scripts/anonymize-signal-events.py` (timing, event types, tool and skill names kept; paths,
ids, prompt arguments and command text synthetic), with a `.meta.json` whose sha256 the test
checks. The leak guard allows `.jsonl` directly in that one folder, only with its `.meta.json`
staged in the same commit, and `sdlc_fixtures_carry_provenance` checks every fixture's
sha256. The script keeps only allowlisted tool, skill and command names.

1. **Derivation** (`signals.rs` tests):
   - Skill `openspec-ff-change` as a Pre/Post pair with one `tool_use_id` yields one `phase_marker` `plan:openspec-ff-change` at the Pre's time.
   - A lone `PostToolUse` Skill `sensei:plan` with no `tool_use_id` yields one marker.
   - Prompts `/opsx:apply x` and `/sensei-build x` yield `execute:/opsx:apply` and `execute:/sensei-build`.
   - `<ide_selection>/opsx:apply</ide_selection>` and `please run /opsx:apply` yield none.
   - Skill `sensei:planner` yields `plan:sensei:planner`. `sensei:plan` does not match `sensei:planner`'s entry, and vice versa.
   - Skills `openspec-explore` and `bmad-agent-pm` yield none.
   - Writes or edits of `openspec/changes/x/proposal.md`, `docs/plans/a.md` and `docs/plan/p/plan.md` each yield one `spec_edit`.
   - An edit of `docs/spec/a.ts` yields a `code_edit` and no `spec_edit`. `README.md`, `specs/001-auth/plan.md` and `tests/specs/001-login/notes.md` yield neither.
   - Skill `openspec:proposal` yields `plan:openspec:proposal`.
   - Skills `opsx:apply`, `opsx:ff` and `openspec-update-change` yield `execute:opsx:apply`, `plan:opsx:ff` and `plan:openspec-update-change`.
   - Prompt `/openspec-apply-change x` yields `execute:/openspec-apply-change`, and `/openspec-explore` yields none.
2. **Pins:** `DERIVE_VERSION == 4`, and `the_code_rule_is_the_derive_version_s` records 4. `the_stage_table_is_the_derive_version_s` fails when an entry is added without a bump.
3. **OpenSpec fixture** (recorded stream):
   - Read at the default idle threshold, 15 minutes (`settings(15)`). The fixture has four base slices, 12:30:32.830–12:31:48.011, 12:33:50.999–12:36:23.764, 16:22:47.783–16:31:17.534 and a session-end tail 19:00:43.949–19:01:00.013; at 15 minutes the first two merge, giving three union intervals and `Z` = 19:01:00.013.
   - `A` is inferred `slice` at the first event (12:30:32.830); `P` is a marker `openspec-ff-change` at the Skill's `PreToolUse`, 12:34:00.147.
   - `E` is a marker `/openspec-apply-change` at 16:22:47.783: that prompt is an IDE-context block, then `/openspec-apply-change` and its argument, and `typed_command` skips the IDE block (C45). It comes before the first `code_edit` (the first `src/` Write's `PostToolUse`, 16:23:15), so the marker wins. The Bash apply sets no boundary.
   - The test asserts each phase's literal milliseconds, worked out once from the fixture's slices: analyze 207 317, plan 143 617, execute 525 815 (509 751 plus the 16 064 tail), `worked_ms` 876 749. Both idle gaps (12:36:23–16:22:47 and 16:31:17–19:00:43) count toward no phase.
   - `review_minutes` is null `not_submitted`, and `analyze_ms + plan_ms + execute_ms == worked_ms`.
4. **sensei fixture:** `/sensei:plan`, a `docs/plans/` Write, `/sensei:build`, code edits, `gh pr create`, then a review agent and fix edits. Every boundary's source and evidence is asserted, with review `inferred` `pr_created`. All four values are literal milliseconds, summing to `worked_ms`.
5. **No-framework fixture:** reads, code edits, `git push`. `plan_minutes == 0` and `P` is absent. `E` is inferred `code_edit`, `R` is inferred `pushed`, and the sum equals `worked_ms`.
6. **Capping fixtures:**
   - A second `ff-change` after the apply leaves `P` at the first one.
   - `/sensei:plan` in a later session after code edits: plan 0, `P = {at: E.at, source: clamped, evidence: "/sensei:plan"}`.
   - `/sensei:build` 5 minutes before the first `code_edit`: `E` is a marker at `/sensei:build`.
   - A `spec_edit` after the first `code_edit` with no earlier plan evidence: plan 0, `clamped`, evidence `spec_edit`.
   - Marker-only execute (`/sensei:build`, then reads, no edits): `execute_ms` equals the worked time after the marker. `work_started_at` is null `not_started`, and `reasons["review_minutes"] == reasons["submitted_at"] == "not_started"`.
7. **Null table:** one test per row of P5's table asserts each phase's value or reason. Row 3's failed session sets `version_current: true` (a `..Default::default()` one is version-stale, so row 2). T6 adds a no-`P`-no-`E` input to `every_reason_is_a_registered_code`, so the registry check sees `phase_not_reached`.
8. **Version guard:** a ticket with one session's mark at version 3 and only pre-phase signals (code edits, no markers) gives all four phase keys `not_derived` and an empty `phase_boundaries`, while `worked_minutes` and `execution_hours` keep their values. One session failed and one at version 3 gives `reasons["plan_minutes"] == "not_derived"`. These are T5's. T7's (it needs `TrackerMetric::PlanMinutes`):
   - `awaits_derivation(PlanMinutes, …)` is true for that ticket.
   - A ticket mapping both `plan_minutes` and `sessions`, with a version-3 session, gets no field request at all in that pass.
9. **Multi-session:** two sessions a day apart on one ticket, where the gap counts toward no phase. One session linked to two tickets gives both tickets the same phases (D9).
10. **No regression:** apart from the pin updated in item 2 and `version_current: true` added to the two exhaustive `SessionSignals` literals (`ticket.rs` `current()`, `delivery.rs`'s test), and the four phase fields added to the exhaustive `Numerators` literal in `fixture_a_exposes_the_numerators_the_merge_sums` (analyze 0, plan 0, execute 4 min, review 3 min), the existing `ticket.rs`, `signals.rs`, `writeback.rs` and `delivery.rs` tests pass unchanged. A test computes figures for an existing fixture with and without the new signal kinds and asserts every pre-existing field is equal.
11. **Write-back:** the `TrackerMetric::ALL` label test covers 38 values in DDL order. `metric_value(PlanMinutes, …)` writes `mins(plan_minutes)`. A freshly connected tracker has no `tracker_fields` row for the four.
12. **Reason data:** `phase_not_reached` loads at precedence 40, and the Tickets screen renders its summary.
13. **Screen** (`sdlc-figures.spec.ts` and `TicketsScreen.spec.svelte.ts`): for fixture tickets, the Phases row renders four labelled values. The note matches P8's clause tables exactly, including a clamped clause and a cross-day time, and `links: 1 branch, 2 prompt` from mixed link sources. The row list is `cost, defects, timing, phases, rework`. Integrations `METRICS` has 38 labels.
14. **Schema:** `deploy_upgrade.rs` `a_session_signal_kind_an_older_release_created_gains_the_phase_kinds` (a `session_signal_kind` at its 15 previous labels; T7 adds the matching `tracker_metric` test at its 34), passes when run by hand with `--ignored`; no CI job runs it (C43), so the run is recorded with the task. `signal_kinds_are_exactly_the_ddl_enum_labels` pins the DDL, `design.dbml` and `SignalKind` to one list. After the core pin bump, `make test-template` passes in the shell.

## Wrong gate

- **Fixtures shaped to the rules.** Fixture 3 must be the recorded stream, not a hand-built
  approximation.
- **The invariant hides a wrong partition.** Σ = `worked_ms` holds for any partition of
  `[A, Z]`, so fixtures 3–6 assert each phase literally.
- **Markers firing on mentions.** A quoted `/opsx:apply` or a relayed agent message must
  not mark (done gate 1).
- **The backfill reports skipped planning.** A ticket read mid-backfill must show
  `not_derived`, not plan 0 (done gate 8).
- **Old figures move.** Re-derivation adds kinds. Done gate 10 proves no old figure
  changes, so a field mapped to an old metric is not rewritten.
- **`spec_edit` swallows code.** A `.ts` under `docs/spec/` stays code.
- **Inferred phases shown as facts.** The evidence note is required (D7, done gate 13).

## Claims (verified 2026-12-14 by the independent verifier; re-run at build start)

| # | claim | check | expect | actual | verdict |
|---|---|---|---|---|---|
| C1 | the event projection carries `prompt` and `skill` | `rg "AS prompt\|AS skill" crates/store/src/pg_store/session_signals.rs` | 2 lines | :179, :180 | CONFIRMED |
| C2 | the projection reads every event type of a session | the `WHERE` of `session_events_for_signals` | only `session_id = $1` | :183 | CONFIRMED |
| C3 | `typed_command` exists, is private, rejects leading text | `framework.rs:225`; tests :384–397 | present | as expected | CONFIRMED |
| C4 | `under` is the segment rule of `in_framework_dir` | `framework.rs:195–216` | private fn | also used by `in_spec_dir` | CONFIRMED |
| C5 | `DERIVE_VERSION` is 2; a changed version re-selects every session | `signals.rs:24`; `session_signals.rs:118` | 2; `<>` | as expected | CONFIRMED (2026-12-14). Superseded 2026-12-18: develop shipped 3 for core#31, so this slice takes 4 |
| C6 | `compute()` orders `(at, session index, position)` and unions slices | `ticket.rs:223–240` | yes | yes | CONFIRMED |
| C7 | `submitted_at` = first PR, else push, at or after the first `code_edit` | `ticket.rs:350–358` | yes | yes | CONFIRMED |
| C8 | `SIGNAL_FIGURES` gives every listed key the blocked reason | `ticket.rs:205–212` | yes | 32 keys | CONFIRMED |
| C9 | a non-doc file under `docs/` is code | `signals.rs:658` | true | `("/r/docs/a.rs", true)` | CONFIRMED |
| C10 | `is_code` is false under framework folders | `signals.rs:375` | `!in_framework_dir` | present | CONFIRMED |
| C11 | `TicketSdlc` is served whole as `sdlc` | shell `trackers.rs:612` | yes | yes | CONFIRMED |
| C12 | link sources are served per session | shell `trackers.rs:598` | yes | yes | CONFIRMED |
| C13 | `delivery.rs` has an explicit wire list; numerators are never served | `delivery.rs:218, 263–291`; `ticket.rs:102` | yes | yes | CONFIRMED |
| C14 | `tracker_metric` order is pinned to `ALL` (34) | `writeback.rs:190` + label test | yes | yes | CONFIRMED |
| C15 | `phase_not_reached` is not a reason code yet | `rg` in `reason_codes.jsonl` | 0 | 0 | CONFIRMED |
| C16 | framework detection ignores `sensei:*` skills | `framework.rs:405` | None | None | CONFIRMED |
| C17 | the screen renders `ticketSdlcRows` rows `{id,label,figures,note}` | shell `sdlc-figures.ts:21–86` | yes | yes | CONFIRMED |
| C18 | app `METRICS` is in enum order | diff vs DDL | same | 34 = 34 | CONFIRMED |
| C19 | `task_tick` is 0 locally | psql | 0 | 0 | CONFIRMED |
| C20 | nothing computes durations from `phase_started`/`phase_done` | `rg PhaseStarted\|PhaseDone` in both repos | only writers and tests | only a watchdog test appends one; the relay reader named in `runs.rs:209` is in neither repo | CONFIRMED (draft's "relay segments" expectation was stale) |
| C21 | `submitted_via` holds `pr` / `push` | `ticket.rs:356–357` | — | `"pr"`, `"push"` | **was FALSE** in the draft (said `pr_created`/`pushed`); now an explicit map |
| C22 | the version pin test asserts the literal version | `signals.rs:738` | — | `(2, …)` | **was FALSE** in the draft (said `signals.rs` tests pass unchanged); now updated by design |
| C23 | some Skill events have only a `PostToolUse` | psql: Skill by event type, with `tool_use_id` | — | Pre 24 / Post 34; 10 Post without id, all before 2026-11-06 | **was MISLEADING** (draft marked Pre only); now deduped by `tool_use_id` |
| C24 | `sdlc_metrics` precedences 10–39 are taken; `unique (domain, precedence)` | `reason_codes.ddl:32`; jsonl rows | — | contiguous 10–39 | **was MISLEADING** ("after not_submitted"); now 40 |
| C25 | no database test enumerates `tracker_metric` | `rg tracker_metric database/tests` | 0 | 0 | CONFIRMED (draft's conditional dropped) |
| C26 | `sensei:planner` and `sensei:builder` are real skills | shell `marketplace/plugins/sensei/skills/` | present | present | CONFIRMED |
| C27 | full-name matching keeps `sensei:plan` ≠ `sensei:planner` | P2's rule (equality or `:`+entry suffix) | — | by the rule's logic; no code yet | UNCHECKABLE until build; done gate 1 makes it a test (not load-bearing beyond that) |
| C28 | `sensei-muse` ships flat `/sensei-plan`, `/sensei-build`, … | shell `marketplace/plugins/sensei-muse/commands/` | present | `sensei-plan.md`, `sensei-build.md`, `sensei-blueprint.md` | CONFIRMED. Whether its prompts carry `prompt` is unchecked (0 such rows locally); the entries cost nothing if they never fire |
| C29 | `session_signals_for` ignores `derive_version` (B9) and `underived` blocks only on `current`/`failed` | `session_signals.rs:221–224`; `ticket.rs:17–34` | yes | yes | CONFIRMED (basis of the version-guard override) |
| C30 | `docs/plan/` is a real plan folder | `marketplace/plugins/sensei/skills/planner/SKILL.md:34`; `ls docs/plan` | present | present | CONFIRMED |
| C32 | the recorded OpenSpec session's first `code_edit` and slice ends | psql: that session's `session_signals` | — | first `code_edit` 16:23:15; slices end 12:31:48, 12:36:23, 16:31:17, 19:01:00 (a session-end tail from 19:00:43) | **was FALSE** (draft said 16:23:10 and 12:36:22, the Pre and Stop times); fixed in done gate 3. Re-run at T5: the 19:00:43–19:01:00 tail was missed; gate 3 now names it |
| C33 | OpenSpec's colon-form skill names occur | psql: Skill values | — | `openspec:proposal` ×2 | CONFIRMED (added to P2) |
| C39 | OpenSpec's typed commands in local data | psql: first word of `/openspec*`, `/opsx*` prompts | — | `/openspec-apply-change` ×3, `/openspec-explore` ×3, `/opsx:explore` ×3, `/opsx:ff` ×1; no `/opsx:apply` | CONFIRMED. The `/openspec-<skill>` slash forms were missing from P2 (final audit) and are added |
| C40 | a command run through the Skill tool is reported as `<namespace>:<command>` | psql Skill values; shell `marketplace/plugins/sensei/skills/` | — | `sensei:design` ×8, no `design` skill, `commands/design.md` present | CONFIRMED at build start (T1 pre-implementation audit, HIGH); `opsx:*` skill forms added to P2 |
| C41 | OpenSpec ships an `update` plan workflow | OpenSpec source `src/core/profiles.ts` `CORE_WORKFLOWS`; `command-references.ts` | — | `update` → `openspec-update-change` in 1.11.0+, absent in 1.4–1.6 | CONFIRMED at build start (MEDIUM); added to P2 |
| C42 | the daemon's deploy appends a value to an existing enum without a destructive plan | `crates/foundation/src/database.rs:279-349`; dbd 813b7ef `reconcile.rs:2077-2081`, `diff/generate.rs:375`, test `adding_an_enum_value_plans_no_recreation` | — | `ALTER TYPE … ADD VALUE`, `destructive` false | CONFIRMED at T2 audit, and by `a_session_signal_kind_an_older_release_created_gains_the_phase_kinds` passing with no hook |
| C43 | the deploy-upgrade tests run in CI | `rg -- --ignored` Makefile, scripts, `.github` | — | only `placement_never_falls_below_the_floor` | **FALSE** (the tests' ignore reason said rust.yml runs them); attribute corrected, gate 14 runs them by hand |
| C44 | an `apply/before` enum hook and the reconcile can both run on one upgrade | T2 build: `deploy_upgrade` with a `session_signal_kind` hook | — | `dbd reconcile failed: alter enum:sensei.session_signal_kind … enum label "phase_marker" already exists` | **FALSE**: the reconcile plans before the hook runs. The hook was removed. The same probe on an older `tracker_writeback_status` fails the same way on `not_private`: the existing enum hooks (`not_private`, `classify_turn_intent`, `gitlab`, `github`) break the upgrade they were written for. Reported for a separate fix |
| C45 | the recorded OpenSpec session's execute boundary | psql: event 18566 (`UserPromptSubmit`, 16:22:47.783) prompt with `<ide_…>` blocks removed | — | `/openspec-apply-change init-python-backend` | **was FALSE** in gate 3 (said `E` inferred `code_edit` 16:23:15; the analysis listed 16:22:47 only as a prompt). Found by the T3 pre-implementation audit; gate 3 and P8's example corrected, the rule unchanged |
| C46 | the core's pre-commit compares `tracker_metric` with the shell's `METRICS` | `Makefile` `test-fast` → `check-jira-fields-script`; `jira-create-sensei-fields.py` `load_metrics` | — | set equality, and a self-test pinning 34 | **found at T7** (pre-implementation audit); P7 and the plan's order amended |
| C34 | the app's link `source` type lacks `fetch`, which the core writes | shell `types.ts:2094`; core `LinkSource::Fetch` | — | `'branch' \| 'prompt' \| 'commit'` | CONFIRMED (P8 adds it) |
| C35 | write-back holds the whole ticket when any mapped metric awaits derivation | `writeback.rs:747` | — | `if mapped.iter().any(awaits_derivation) { continue }` | **was MISLEADING** ("holds those fields"); P6 reworded |
| C36 | numbered `specs/NNN-*/` folders are root-only by design | blueprint `2026-11-10-ticket-sdd-framework.md:174`; `framework.rs:238` | — | "would also catch `tests/specs/001-login/`" | **was MISLEADING** (draft matched them anywhere); dropped from `spec_edit` |
| C37 | `TrackerMetric::parse` and the label test derive from `ALL` | `writeback.rs:265, 1243` | — | yes | **was MISLEADING** (listed as edits); P7 reworded |
| C38 | every spec this slice amends lives in the core | `rg --files` in the shell for `docs/spec` | none | none | **was MISLEADING** (screen spec placed on the shell branch); order of work fixed |
| C31 | the screen specs pin "21 SDLC" / "34" / four SDLC rows | `tracker-metrics-writeback.md:12`, `tracker-sdlc-metrics.md:677`, `workspace-integrations.md:105`, `workspace-tickets.md:47,161`; shell specs | present | present | CONFIRMED (now in P7/P8) |
