---
name: Ticket phase inference
description: Analysis — infer each tracker ticket's analyze, plan, execute and review time from the hook event stream, independent of update_phase
date: 2026-12-14
stage: analysis
playbook: change_flow
depends_on:
  - spec/daemon/tracker-sdlc-metrics.md
  - spec/daemon/tracker-metrics-writeback.md
  - blueprints/2026-11-10-ticket-sdd-framework.md
next: /sensei:design
---

# Ticket phase inference (analysis)

## 1 · The ask, restated from what is there

"How long did a ticket spend in analysis, planning, execution and review?" has no answer
today. Two things look like they might answer it, and neither does:

- **`update_phase`.** The MCP tool writes `sensei.workflow_state` (one row per workspace,
  overwritten) and, only while the workspace has an active run, appends `phase_done` /
  `phase_started` rows to `activity.run_events` (`crates/store/src/pg_store/runs.rs:194`,
  `crates/model/src/runs.rs:212`). It records a phase only when an agent chooses to call it.
  Those rows carry no ticket, and nothing turns them into durations.
- **The ticket SDLC figures** (`crates/engine/src/sdlc/ticket.rs`, spec
  `tracker-sdlc-metrics`) already give `work_started_at` (first `code_edit`),
  `submitted_at` (first PR, else push), `execution_hours` (the wall span between them),
  `worked_minutes`, holds and post-submission rework. They have no analysis or planning
  boundary, and nothing calls any span "review".

The restated need: **split each ticket's worked time into four sequential phases, inferred
from what its sessions did, whatever workflow the agent followed**: sensei commands, an SDD
framework (OpenSpec, Spec Kit, Kiro, BMAD) or none.

## 2 · Grounding: what was read

| Looked at | Found |
|---|---|
| `activity.assistant_events`, last 30 days | 6,025 events. PreToolUse: Bash 1,892, Edit 114, Write 88, **Read 39**, Skill 8, Agent 4. Reads go through Bash (`cat`, `rg`, `grep`, `ls`, `sed -n`) far more than through `Read` |
| `update_phase` calls, all time | 47, every one from the sensei repository itself. A customer workspace using OpenSpec has **0**, and no runs |
| `activity.session_signals` | 109 sessions derived. `slice` 1,724, `prompt` 1,060, `run_unknown` 868, `code_edit` 338, `pushed` 147, `review` 86, `pr_created` 26, `review_fix` 12, **`task_tick` 0** |
| `activity.sessions.sdd_framework` | 49 of 110 sessions `openspec`, 61 none |
| `sensei.session_task_links` | 9 links, 8 sessions, **5 of 1,069 tickets** have a linked session (8 by `prompt`, 1 by `branch`) |
| `crates/model/src/model/sdlc/signals.rs` | `derive_signals` is pure over projected events; `is_code` excludes doc types, agent folders and framework folders; `EDIT_TOOLS` = Edit, MultiEdit, Write, NotebookEdit; `DERIVE_VERSION = 2` re-derives older sessions |
| `crates/model/src/model/sdlc/framework.rs` | `SIGNATURES` already names each framework's prompts (`/opsx:`, `/speckit.`, `/bmad-`), skills (`openspec-`, `speckit-`, `bmad-`), paths and commands. Detection decides *which* framework, not *which stage* |
| `crates/engine/src/sdlc/ticket.rs` | `compute()` unions slices across a ticket's sessions (`union_slices`), so worked time and holds are already per ticket and gap-aware |
| `crates/engine/src/tracker/writeback.rs`, `database/ddl/enum/sensei/tracker_metric.ddl` | Write-back maps `TrackerMetric` variants to ticket figures; a new mappable figure is a new enum value |
| `crates/engine/src/dojo/delivery.rs:270` | The dōjō receives numerator fields (`execution_ms`, `worked_ms`, …) from the same figures |
| shell `app/src/lib/sdlc-figures.ts`, `types.ts` | The Tickets screen renders the figures by key with a formatter |

### One ticket's event stream

A real OpenSpec ticket ("initialise the Python backend"), one session, read event by event:

| Time | What happened | Phase |
|---|---|---|
| 12:30:57 | prompt; Bash `openspec list`, `glab issue view`, `cat`, `grep` | analyze |
| 12:31:46 – 12:33:50 | waiting for the user's answers | (hold) |
| 12:34:00 | Skill `openspec-ff-change`; Writes `openspec/changes/<c>/proposal.md`, `specs/*`, `design.md`, `tasks.md` | plan |
| 12:36:22 – 16:22:47 | **3h46m idle** | (hold) |
| 16:22:47 | prompt; 16:22:52 Bash `openspec instructions apply`; 16:23:00 Bash `cat > pyproject.toml` | (plan, by the rules below) |
| 16:23:10 | first `Write` of `src/**` (the first `code_edit`); then `tests/**`, `pytest` | execute |
| 16:31:15 | stop; no PR, no push | (review not reached) |

The phases are plain in the stream. Two kinds of evidence are missing from the signals
today: **completed edits under a spec or plan folder** and **framework stage markers**
(Skill calls, typed slash commands). Analysis needs no evidence of its own: under D1 it
is everything before plan.

### Surprises (the assumptions this corrected)

1. **Wall time is wrong.** This ticket's session spans 4h but has about 12 minutes of work.
   Phase durations must be worked time (the slice union), as `worked_minutes` already is.
2. **Reads are Bash, and that doesn't matter here.** Reads go through `cat`, `rg` and
   `grep` far more than through `Read`. The first draft planned a read classifier for
   analysis. Sequential windows (D1) make it unnecessary: analysis is the time before the
   plan boundary, whatever happened in it.
3. **`task_tick` is zero everywhere.** OpenSpec's apply ticks tasks with
   `sed -i 's/- \[ \]/- [x]/' tasks.md`, which `ticked()` (Edit/Write only,
   `signals.rs:379`) never sees. Code written through Bash heredocs or `python3` edits
   isn't a `code_edit` either: in the stream above, the first code is written at 16:23:00
   by Bash, but execute is inferred from 16:23:10. Both are existing defects that
   undercount the SDLC figures. **Separate issue**, not this slice (D4).
4. **`update_phase` cannot be the source, not even as one marker among several.** Agents
   call it only under sensei commands, it records nothing outside a run, and the event
   projection (`SignalEvent`, `signals.rs:32`) carries no phase argument. It is dropped as
   a marker (D6).
5. **sensei's own commands are not framework evidence.** `framework.rs` returns `None` for
   `sensei:*` skills by design (test at `framework.rs:405`, blueprint B3). Stage markers
   are a different concern from framework detection, so they get their own table.
6. **The sample is small.** Five tickets have linked sessions, so the design must be proven
   on fixtures built from real streams, not on a live distribution.

## 3 · Decisions

From the user, 2026-12-14:

| # | Decision |
|---|---|
| D1 | **Sequential windows.** A ticket's work moves analyze → plan → execute → review. Each phase starts at a boundary and ends where the next starts. A phase's figure is the **worked time** (slice union) inside its window |
| D2 | **Explicit markers win where present; inference fills the rest.** A stage marker sets a boundary; without one, the first evidence of the phase does |
| D3 | **Review = after submission**: worked time from `submitted_at` to the ticket's last activity. It includes post-submission rework, so `rework_minutes` ⊂ `review_minutes` |
| D4 | The `task_tick`-via-sed and Bash-written-code gaps go to a **separate issue** |
| D5 | Surfaces: **ticket figures + daemon API**, the **Tickets screen**, and **tracker write-back** (mappable, unmapped by default, as with every SDLC figure, D9 of the parent) |
| D7 | **Show the evidence** on the Tickets screen: for each boundary, the signal that set it and its source, and the ticket link's source (`prompt` / `branch`), so a developer can contest a figure. The other safeguards offered (an experimental tag, withholding low-confidence write-back, developer exclusion) were declined |

Resolved in this analysis from the depth check:

| # | Decision | Why |
|---|---|---|
| D6 | Markers are **Skill calls and typed slash commands only**. `update_phase` and framework CLI runs (`openspec instructions apply`) are not markers | `update_phase` contradicts the goal (no agent cooperation), and the projection has no field for it. CLI text in Bash is fragile (`echo`, `cat`, quoting). A CLI marker is a named follow-up |
| D8 | **Baseline safeguards:** the figures use the ticket figures' existing read gate; write-back maps only the four minute figures, never boundary timestamps or sources; the screen labels review "after submission"; `phase_marker.ref` holds only the phase name, never command text | persona review: the figures describe a person's work and land in a shared tracker |
| D9 | A session linked to two tickets counts toward both, as `worked_minutes` already does, and its markers count for both | existing behaviour; splitting a session between tickets is a separate problem |

## 4 · The boundaries

### Evidence

| Boundary | Marker (D2, D6) | Inferred otherwise |
|---|---|---|
| analyze starts | none | the start of the ticket's first union interval |
| plan starts | a plan-stage marker (table below) | the first `spec_edit` |
| execute starts | an execute-stage marker | the first `code_edit` (= `work_started_at`) |
| review starts | none | `submitted_at` (unchanged definition) |
| work ends | none | the end of the union's last interval |

### Stage markers

One table, held in the model crate next to `framework::SIGNATURES` but separate from it
(surprise 5). A marker is a `PreToolUse` `Skill` whose `tool_input.skill`, after any
`plugin:` prefix, matches the skill column, or a `UserPromptSubmit` whose typed command
(`framework::typed_command`) matches the prompt column. Matching is exact on the name
after the prefix.

| Source | Plan stage | Execute stage |
|---|---|---|
| OpenSpec | skills `openspec-propose`, `openspec-new-change`, `openspec-ff-change`, `openspec-continue-change`; prompts `/opsx:propose`, `/opsx:new`, `/opsx:ff`, `/opsx:continue` | skill `openspec-apply-change`; prompt `/opsx:apply` |
| Spec Kit | prompts `/speckit.specify`, `/speckit.plan`, `/speckit.tasks` and the `/speckit-` forms; skills of the same names | prompt `/speckit.implement`, `/speckit-implement`; skill of the same name |
| sensei | skills `sensei:blueprint`, `sensei:plan`, `sensei:design`; prompts `/sensei:blueprint`, `/sensei:plan`, `/sensei:design` | skill `sensei:build`; prompt `/sensei:build` |
| Kiro, BMAD | none: **inference only** (Kiro has no commands; BMAD's skills are agent personas, not stages) | none |

Every other stage is not a marker. That covers explore, clarify, analyze, verify, archive,
review, validate and checkpoint.

### `spec_edit`

A completed edit (a `PostToolUse` of an `EDIT_TOOLS` tool, as `code_edit` is) whose path
is under a framework folder (`framework::in_framework_dir`), or under `docs/plans/`,
`docs/spec/` or `docs/blueprints/` relative to the repository. `is_code` already excludes
all of these, so an edit is never both a `code_edit` and a `spec_edit`. Any other doc edit
(a README) is neither.

### Rules

- **Order.** Signals are ordered as `compute()` orders them today: `(at, session index,
  position)` (`ticket.rs:235`). Each boundary is a timestamp.
- **Execute** starts at its marker, but never later than the first `code_edit`: the
  earlier of the two.
- **Monotone.** A boundary earlier than the one before it is clamped to it, and its source
  becomes `clamped`. A later marker for an earlier phase (a second `ff-change` after apply,
  or `/sensei:plan` in a later session after code was edited) does not reopen that phase.
- **Windows are half-open**, `[start, next start)`. The last window is closed at the end
  of work. Equal boundaries give an empty window.
- **Minutes.** Each phase's milliseconds are the union intervals **clipped** to its window
  and summed. Idle gaps between intervals, holds and gaps between sessions count toward no
  phase. Minutes are those milliseconds ÷ 60,000.
- **Invariant, exact on milliseconds:** `analyze_ms + plan_ms + execute_ms + review_ms =
  worked_ms` over the non-null terms. Rounded minutes on the screen and in write-back
  (W3, rounded per figure) need not sum exactly.
- **Sources:** `marker`, `inferred` or `clamped` per boundary, with the signal's time.

### Null and zero

| Ticket state | analyze | plan | execute | review |
|---|---|---|---|---|
| no sessions / not derived / no slices | null, the existing reason (`no_sessions`, `not_derived`, `no_activity`) | same | same | same |
| worked, no plan or execute evidence | all worked time | null `not_started` | null `not_started` | null `not_submitted` |
| plan evidence, no execute evidence | up to plan start | to end of work | null `not_started` | null `not_submitted` |
| execute evidence, no plan evidence | up to execute start | **0** (skipped) | to submission or end | null `not_submitted` if not submitted |
| submitted | as above | as above | up to `submitted_at` | from `submitted_at` to end of work |

Zero means the ticket moved past the phase without evidence of it, which is a fact
about the stream, not a failed read. Null always carries a reason, as every SDLC figure
does. A ticket reopened after submission stays in review (§7).

### Relation to existing figures

- `execute_minutes` is **not** `execution_hours`. The latter is the wall span from the
  first code edit to submission. The former is worked time, and its window may start
  earlier, at an execute marker. The screen labels them "execution time (wall)" and
  "execute (worked)".
- `rework_minutes` ⊂ `review_minutes` (D3). `worked_minutes` is the sum of the four.

## 5 · Impact map (change_flow)

| Area | Change | Risk |
|---|---|---|
| `sensei.session_signal_kind` (`database/ddl/enum/sensei/session_signal_kind.ddl`), `database/design.dbml` | append `phase_marker` and `spec_edit` | additive. Core schema release, then the shell's `make test-template` |
| `model/sdlc/signals.rs` | `SignalKind` variants and `parse`/`as_str`; derive both kinds; bump `DERIVE_VERSION` → 3; extend `the_code_rule_is_the_derive_version_s` to pin the stage table | re-derivation of the derived sessions (109 locally). Pure |
| `model/sdlc/` stage table (new, beside `framework.rs`) | the stage-marker table and its matcher | none |
| `engine/sdlc/ticket.rs` | boundaries, the four `*_minutes`, boundary times and sources on `TicketSdlc`; `analyze_ms` … in `Numerators` for the exact invariant; the four keys added to `SIGNAL_FIGURES` (`ticket.rs:130`) so they wait for derivation | additive. Figures are computed at read, so no cache to refresh |
| `engine/tracker/writeback.rs`, `tracker_metric.ddl`, `design.dbml`, `database/tests/dojo/delivery_effort.sql` | four `TrackerMetric` values **appended** (the order is the write and hash order, pinned by a test); `ALL` grows from 34 to 38 | additive. Existing mappings keep their order and hashes |
| shell `handlers/tickets.rs` | serves the new fields (serialised from `TicketSdlc`) | none beyond serde |
| shell `app/src/lib/types.ts`, `sdlc-figures.ts`, Tickets screen | the four figures, review labelled "after submission", and the evidence per boundary plus link source (D7) | UI only |
| `engine/dojo/delivery.rs` | **untouched**: its field list is explicit and `numerators` is never served, so nothing leaks to the dōjō | none |

Order of work: core signals → core ticket figures → core write-back → core release and
tag (human-gated, `make release-core`) → shell pin → shell API and screen.

## 6 · Done, observably

1. **OpenSpec fixture**, anonymised from §2's stream:
   - Boundaries: analyze at 12:30:57 (`inferred`); plan at 12:34:00 (`marker`,
     `openspec-ff-change`); execute at 16:23:10 (`inferred`, the first `code_edit`; the
     Bash apply at 16:22:52 is not a marker, D6).
   - Minutes: each phase equals the fixture's slice union clipped to its window. The test
     writes these as literal milliseconds, worked out by hand from the fixture. Plan is a
     few minutes, not 3h49m: the 12:36:22–16:22:47 idle is excluded.
   - `review_minutes` is null with `not_submitted`.
   - `analyze_ms + plan_ms + execute_ms = worked_ms` exactly.
2. **sensei fixture**: `/sensei:plan`, a `docs/plans/` edit, `/sensei:build`, code edits,
   a PR, a review agent and fixes after the PR. Expected: every boundary's source and
   literal milliseconds, with review starting at the PR.
3. **No-framework fixture**: reads, code edits and a push, with no markers. Expected:
   plan = 0 (not null), execute and review `inferred`, literal milliseconds.
4. **Monotone fixtures**: a second `ff-change` after apply leaves plan unchanged. A
   `/sensei:plan` in a later session after code was edited gives plan = 0 with source
   `clamped`. A `/sensei:build` before the first edit starts execute at the marker.
5. **Multi-session fixtures**: two sessions a day apart on one ticket, where the gap counts
   toward no phase; and one session linked to two tickets, which counts for both (D9).
6. **No `update_phase`**: none of the fixtures contains an `update_phase` event.
7. **No regression**: after the `DERIVE_VERSION` bump, every existing ticket figure is
   unchanged on the existing `ticket.rs` and `signals.rs` fixtures.
8. **Surfaces**: the ticket figures endpoint returns `analyze_minutes`, `plan_minutes`,
   `execute_minutes`, `review_minutes`, their boundary times and sources. The four
   metrics can be mapped for write-back, and adding them creates no mapping. The Tickets
   screen renders the four values, with review labelled "after submission", plus each
   boundary's evidence and the link source (component test).

## 7 · Out of scope

- The `task_tick` / Bash-edit signal gaps (D4, separate issue).
- Framework CLI runs as markers (D6, follow-up).
- Dōjō rollups, and phase figures in the sprint and project views.
- Per-person phase time, and splitting a shared session between tickets.
- Reopening phases: a ticket that plans again after executing stays in execute; one
  worked on again after submission stays in review.
- Developer exclusion, an experimental tag, and withholding low-confidence write-back
  (declined, D7).
- Changing `update_phase` or the run-event bridge.

## 8 · Open for design

- Whether to skip a ticket's first session when it holds nothing but a prompt (two linked
  sessions here last 4 s and 22 s). Default: don't skip; such a session adds a few seconds
  of analysis.
- The Tickets screen layout for the four figures and their evidence.
