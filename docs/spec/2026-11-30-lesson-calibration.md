# Lesson calibration: from detected corrections to trusted rules (#569 follow-up)

Detection quality (#485) answers "did we catch the correction". This answers
the next two questions: "does the correction deserve to become a rule" and
"how much power should the rule get". Too thin and rules are ignored; too
strong and the ruleset becomes a problem in itself (bloat, staleness,
overfits, conflicts).

## Where the pipeline stands

- Turns get intent labels (#447/#485). `inference.corrections` clusters
  recurring corrections (signature, count, workspace_ids, instances).
- The heuristic generator + LLM consolidation emit recommendations
  (`inference.recommendations`: status/verdict lifecycle, evidence jsonb,
  snooze, materialized_ref). Humans preview/accept; rules materialize to
  `~/.sensei/rules.md`. Playbook rules reweight by FTR with a min-sample
  guard. `detected_patterns.lifecycle` runs suggested → gap → rule.
- Gaps: counts can pile within one session; no cross-session independence
  requirement. No repo-first → global promotion path for learned rules.
  Adoption is binary (pending → accepted) with no suggest/default/enforce
  gradient. No expiry/decay wiring (`audit_stale` exists only as an action
  type). No contradiction check against existing rules. Provenance exists
  in-DB (instances/evidence) but the accept surface is not required to
  show it.

## Design: the calibration ladder

A correction becomes a candidate, a candidate becomes a proposal, a proposal
becomes a rule, a rule earns strength — each transition gated, each rung
reversible.

### 1. Recurrence gate (kills overfits)

A cluster becomes a proposal candidate only after **3+ independent
occurrences**: distinct sessions, and at least 2 distinct days. Count alone
is not enough — five corrections in one frustrated session are one data
point, not five. Rationale: nearly every bad rule starts life as a
single-incident anecdote.

### 2. Provenance (earns trust)

Every proposal carries its incidents: the 3+ triggering corrections with
session links and short quotes. Every adopted rule keeps them. The accept
screen MUST render the incident list — a rule you can interrogate gets
kept; a mystery rule gets deleted. Rejected proposals keep their incidents
too, so a re-proposal says what changed.

### 3. Scope narrow-first (contains blast radius)

New rules land at the narrowest scope that covers their incidents
(folder → workspace; workspace → global only after cross-workspace
recurrence, 2+ workspaces). A wrong narrow rule irritates one project; a
wrong global rule poisons everything. Promotion is explicit and logged.

### 4. Strength gradient (anti-brittleness)

Rules graduate by evidence instead of landing fully armed:

- `suggest` — surfaced in context, one-click dismiss. Default landing state.
- `default` — applied unless the context argues otherwise.
- `enforce` — checker-backed; violations refuse or loudly warn.

Graduation signals: accept rate, dismiss rate, FTR deltas on matching
sessions (extends the existing playbook reweight). Demotion is automatic
on negative signal; `enforce` always requires explicit human promotion,
never auto-graduation.

### 5. Decay (kills rot)

A rule untriggered in 90 days is demoted one strength level and flagged
for re-confirmation; a second quiet 90 days archives it (restorable, with
provenance intact). This wires up `audit_stale` as a scheduled pass, not
a label.

### 6. Conflict check (kills contradictions)

Each new proposal is checked against active rules for contradiction
(embedding similarity + an LLM judge on the top candidates) before it is
offered. A conflict blocks the proposal with both rules cited; resolving
it (revise/retire/supersede) is part of the accept flow.

### 7. Kill switch (the safety valve)

Disable-without-delete on every rule, one click, from wherever the rule
is shown. Disabled rules keep provenance and can be re-enabled. This is
what makes adopting rules psychologically safe.

### Rule content contract (the "too thin" side)

A proposal is complete only with: situation (when it fires), action (what
to do instead), why (one line), and ≥1 linked incident. "Write clean code"
is rejected at generation time; "in Rust handlers return X not Y because Z
(3 incidents)" ships.

## Metrics (how we know it works)

- Proposal acceptance rate (target: rising; a falling rate means the gate
  is too loose, not that users are picky).
- Rule survival at 90 days (target: high; churn means over-eager adoption).
- FTR delta on sessions matching enforced rules vs baseline.
- Time-to-first-value: sessions from first correction to first adopted rule.

## Slices

### Slice 1 — Recurrence gate + provenance (this spec's core)

1. `corrections` gains cross-session accounting (distinct session count,
   distinct-day count — computed from instances, no schema change if
   instances carry session+timestamp; add columns if not).
2. Generator: clusters below 3 sessions / 2 days never propose (unit +
   analyzer tests).
3. Accept surface renders the incident list (session links + quotes);
   rejected proposals record incidents + reason.
4. Acceptance: a single-session cluster of 5 does NOT propose; a
   3-session cluster does, with all incidents visible; proposal
   acceptance rate instrumented.

### Slice 2 — Scope gradient + conflict check

1. Learned rules adopt at incident scope; cross-workspace recurrence (2+)
   proposes promotion (explicit accept).
2. Contradiction check blocks conflicting proposals with both rules cited.
3. Acceptance: repo-only lesson stays repo-scoped; a conflicting proposal
   is blocked with citations, resolvable via revise/retire/supersede.

### Slice 3 — Strength gradient + decay + kill switch

1. `suggest`/`default`/`enforce` lifecycle on adopted rules; FTR +
   accept/dismiss signals graduate/demote (enforce = human-only).
2. 90-day quiet demotion + archive; `audit_stale` scheduled pass.
3. One-click disable everywhere a rule renders.
4. Acceptance: an ignored rule demotes itself; a harmful rule is one
   click from silent; FTR deltas reported per enforced rule.

## Non-goals (this spec)

- Changing detection (#485 owns recall/precision).
- Share-review / federation mechanics (#569 owns the loop plumbing; this
  spec owns what the loop is allowed to conclude).
- New enforcement checkers beyond the lifecycle hooks.

## Open questions

1. Exact recurrence constants (3 sessions / 2 days): start here, tune from
   the acceptance-rate metric — or user override?
2. Should `enforce` exist at all in v1, or cap the gradient at `default`
   until the loop has operating history? Recommendation: cap at `default`
   for v1; `enforce` needs the conflict + decay machinery proven first.
