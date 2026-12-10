# 04 — Build plan, sync requirements, and pilot runbook

## Starting point (verified against Sensei v0.29.3 schema)

Sensei already captures sessions, turns with correction/principle
intent, tool events, deterministic lifecycle signals, token and cost
totals, code-graph context, and tracker linkage. An LLM process
analyzer already scores spec depth, spec deviation, refuted
findings, and shallow analysis, with verbatim evidence quotes.
Two tables exist but have no writer yet: `activity.session_facets`
(stage, goal outcome, underlying goal) and
`activity.session_facet_tags` (goal and friction multisets).
The build below finishes those writers and adds only what the
facet framework needs. No new capture layer is required.

## Build increments

### B1 — Facet pass writer (unblocks stage and outcome labels)

Populate `session_facets` and `session_facet_tags` in the existing
gated analyzer pass (same gate as `sessions.process_analyzed_at`).
Closed vocabularies only. Stage from the existing `work_stage`
enum; friction tags from a versioned list owned by this design
(start: `silent_assumption`, `lost_context`, `weak_verification`,
`edit_before_read`, `retry_storm`, `context_pressure`,
`scope_deviation`, `thin_spec`). Ungrounded rows are dropped, per
the existing evidence rule. Acceptance: ≥95% of new sessions carry
a stage or an explicit `unclear`; spot-check agreement reported.

### B2 — Facet judgements (extends the process analyzer)

Add per-episode facet calls (F01–F17, doc 01) to the process
analyzer output. Evidence quotes land in
`activity.session_process_evidence` with the facet id as the
signal value. `props.process` gains a `facets` object per session.
Deterministic pre-signals (doc 02 tier T1) are computed first and
handed to the model, so the model judges behaviour instead of
recounting events. Acceptance: every stored call has ≥1 verbatim
quote; sampled human agreement measured per facet before scores
are shown to participants.

### B3 — Deterministic facet signals

Pure-feedback signals computed from existing tables, no model:
edit-before-read bursts, parallel-track counts, correction
recurrence after principle turns, tokens and cost per accepted
result, fast-accept-then-rework (accept followed by edits to the
same files in later episodes). These feed B2 and stand alone where
the model is unavailable.

### B4 — Person profile and export

Aggregate episodes by git identity (`get_user_for_workspace`
resolution) into facet levels with coverage badges per doc 02.
Materialise as derived rows in a new `published`-style view, gated
by the sharing stance: nothing leaves the machine below
`sharing=derived`, and derived rows carry no transcript prose,
only facet levels, badges, counts, and evidence references.
Explicit non-goals: no organisation-structure fields and no
cross-person ranking or comparison fields in this increment.

### B5 — Gap assistance wiring

Pattern detector over B4 outputs (doc 03 gap types) emitting:
proposed memories into the existing triage flow, checklist
prompts keyed by lifecycle stage, and the periodic self-review
digest. Effectiveness tracking reuses the memory outcome flow:
a guideline whose friction tag does not decline within two
windows is flagged for retirement review.

### B6 — Pilot operations config

Extend the `transcript_raw` retention window for pilot subjects
only. Audit workspace classification (official versus personal)
before first scoring. Default pilot stance to `private`, with
`derived` opt-in per participant at digest time. Freeze facet and
friction vocabularies for the 12 weeks; changes ship after review.

## Sync requirements

Derived profile rows (B4) are the only synced artifact. Rules:

- Sync requires the person's sharing stance at `derived` or higher.
  Below that, scoring still runs locally and nothing leaves the machine.
- Synced rows carry facet levels, badges, counts, window, and
  generation time only. No transcript prose, prompts, evidence
  quotes, or repo contents ever sync through this path.
- Rows are keyed by the git identity resolved for the workspace
  (`get_user_for_workspace` resolution), linked to the Dōjō through
  the existing workspace `dojo_id` association. No separate identity
  store is introduced.
- Lowering the stance below `derived` stops further sync. Already
  synced derived rows expire under the Dōjō retention policy.
- Sync failure never blocks scoring, digests, or guidance. The
  local profile remains authoritative for the person.

## Pilot runbook (12 weeks, volunteer cohort)

| Weeks | Activity | Exit check |
|---|---|---|
| -2 to 0 | Consent, workspace classification, retention config, vocabulary freeze | Classification audit signed off; zero unclassified workspaces scoring |
| 1 to 4 | Capture; B1/B2 in shadow mode (scores computed, not shown) | Stage labelling ≥95%; evidence-quote coverage 100% |
| 5 to 8 | First digests to participants only; calibration walkthroughs on a stratified sample | Per-facet log-vs-assessor agreement published to cohort |
| 9 to 12 | Gap assistance live for cohort (guidelines, checklists, digest v2) | Friction trends per participant; guideline retire/keep calls made |
| 12 | Pilot review | Coverage distribution, agreement rates, participant usefulness rating, boundary audit (below) |

Cohort shape: 15–30 volunteers spanning junior-to-senior experience
and at least two work types (for example product engineering and
quality or analysis work). Experience spread is for calibration
range only. It is never shown in reports and never becomes a label
Sensei stores.

## Scope audit (how we prove the scoring stayed generic)

- Schema grep: no organisation-structure identifiers in any
  Sensei table, view, or export produced by B1–B5.
- Export inspection: exported profiles match the profile format
  in `02-evidence-and-scoring.md` exactly.
- Input-path check: no Sensei pass ingests external assessment
  labels. The import process simply does not exist.
- Retention check: raw transcripts for pilot subjects pruned on
  the extended schedule only; personal workspaces excluded from
  ingest scoring from day one.

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| Participants game visible metrics | Score demonstrated behaviour across many episodes; calibration walkthroughs; never publish thresholds |
| Thin evidence read as low skill | Badge beside every level; `none` renders as "not evidenced"; opportunity note per facet |
| Surveillance perception | Participant-first digests; private default stance; evidence quotes visible to the person; mute controls |
| Non-coding work invisible | Coverage gaps shown honestly; no facet scored from absent work types |
| Model judgement drift | Vocabulary freeze; per-facet agreement gates; deterministic signals anchor calls |
