# Plan — ticket phase inference

Spec: `docs/spec/daemon/ticket-phase-inference.md` (P1–P9, done gate 1–14).
Analysis: `docs/analysis/2026-12-14-ticket-phase-inference.md`.
Branch: core `feature/ticket-phase-inference`; shell gets its own branch after the core tag.
Rule: TDD — a failing test commit, then the change commit. Re-run the spec's claims ledger
at the start of T1.

## Phase 1 — core signals

| id | task | spec | deps | done gate |
|---|---|---|---|---|
| T1 | Stage table `model/sdlc/stages.rs`: `Phase`, `StageMarker`, `STAGE_MARKERS`, skill/typed-command matchers | P2 | — | 1 (matching rows) |
| T2 | Schema: append `phase_marker`, `spec_edit` to `session_signal_kind` (DDL + `design.dbml`), fix the `code_edit` comment, the `ref` comments; `SignalKind` variants, `as_str`, `parse` | P1 | — | 14 (template) |
| T3 | `derive_signals` emits `phase_marker` (Skill deduped by `tool_use_id`; typed prompts) and `spec_edit`; `typed_command`/`under` `pub(crate)`; `DERIVE_VERSION` 4 (3 went to core#31 on develop); both pin tests | P1 | T1, T2 | 1, 2 |

## Phase 2 — core figures

| id | task | spec | deps | done gate |
|---|---|---|---|---|
| T4 | Version guard: `SessionSignals.version_current` filled by `session_signals_for` | P6 | T3 | 8 |
| T5 | Boundaries, capping, minutes, null/precedence table, `TicketSdlc` fields, `PhaseBoundary`, `Numerators`, `SIGNAL_FIGURES`; recorded OpenSpec fixture + sensei, no-framework, capping, multi-session fixtures; no-regression test | P3–P6 | T3, T4 | 3–7, 8 (figures), 9, 10 |

## Phase 3 — core data and write-back

| id | task | spec | deps | done gate |
|---|---|---|---|---|
| T6 | Reason code `phase_not_reached` (precedence 40); a no-P-no-E input in `every_reason_is_a_registered_code` | P7 | — | 12 |
| T7 | `tracker_metric` appends (DDL + dbml), `TrackerMetric` + `ALL` 38 + `as_str` + `metric_value`; whole-ticket hold test | P7 | T5 | 8, 11 |
| T8 | Spec amendments: parent S2/S6/S8/S9, counts 21→25 / 34→38, `workspace-tickets.md`, `workspace-integrations.md` | P7–P9 | T5, T7 | — |

## Phase 4 — release (human gate, halt)

| id | task | deps |
|---|---|---|
| T9 | Core release + tag (`make release-core`) — **stop for the human** | T1–T8 |

## Phase 5 — shell

| id | task | spec | deps | done gate |
|---|---|---|---|---|
| T10 | Pin the new core tag; `make test-template`; local schema apply | P6 | T9 | 14 |
| T11 | `types.ts` (figures, `PhaseBoundary`, link `fetch`), fixtures, `ticketSdlcRows` Phases row + evidence note + links arg, timing label, TicketsScreen row test | P8 | T10 | 13 |
| T12 | Integrations `METRICS` + the two 34→38 literals (+ `TrackerMetric` type values). **Done with T7, ahead of T9** (C46): shell `feature/ticket-phase-inference` eab537ed, b79e2554 | P8 | — | 13 |
