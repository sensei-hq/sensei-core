# 03 — From gaps to improvement assistance

## Principle

Sensei does not set targets for people. It notices patterns in a
person's own evidence and offers help Sensei is uniquely placed to
give: rules, guidelines, checklists, and nudges at the moment of
work. A gap is a repeated pattern, never a single episode and never
a comparison with another person.

## Gap types Sensei can detect

| Gap type | Definition | Example signal |
|---|---|---|
| Repeated friction | Same friction tag in ≥4 episodes in 90 days | `silent_assumption`, `lost_context`, `weak_verification` |
| Correction loop | Same correction intent recurs after being corrected | Principle turns stated but not applied later (F17) |
| Stage concentration | Rework clusters in one lifecycle stage | `fix` stage holds most corrections while `plan` scores thin |
| Unexercised facet | Facet with `none` badge across a full window | Person never observed verifying, framing, or debugging |
| Stagnation | Same demonstrated level and same friction for 2+ windows | F08 stuck at L1 with fast-accept-then-rework pattern |
| Cost leak | Tokens or retries per result far above own baseline | Retry storms, context-pressure repeats (F15) |

## Assistance mechanisms (in order of intrusiveness)

1. **Guideline proposal.** A recurring pattern becomes a proposed
   memory in Sensei triage (`propose_memory` flow). A human accepts
   it through the normal review flow. Accepted rules then load into
   future sessions automatically. Nothing auto-applies.
2. **Checklist at the right stage.** Stage-specific prompts injected
   into the workflow: framing questions before `build`, verification
   checks before `operate`, assumption listing before `plan`.
3. **In-session nudge.** Only for high-confidence, high-cost
   patterns: edit-before-read bursts, accept-without-verify streaks,
   retry storms. One nudge per pattern per week, dismissible, and
   dismissal is recorded as a preference, not a failure.
4. **Playbook and skill suggestion.** When friction matches a known
   playbook or library skill, Sensei recommends it through the
   existing playbook recommendation path.
5. **Self-review digest.** A periodic personal summary: facets,
   badges, top friction, and what changed since last time. The
   person chooses goals against this digest. Nobody else sets them.

## Assumed-but-unstated expectations Sensei should surface

These are the implicit rules good work follows that nobody writes
down. Each becomes a candidate guideline the first time evidence
shows it being violated repeatedly.

| Unstated expectation | Observable form | Assistance |
|---|---|---|
| State assumptions before acting on them | Silent-assumption corrections | Assumption-listing checklist at `analyze`/`plan` |
| Read before editing | Edit-before-read episodes | Nudge plus "explore first" guideline |
| Verify before accepting AI output | Fast accept, later rework on same files | Verification checklist; regression-test reminder |
| Confirm the fix, do not just stop correcting | Correction ends without test/build act | Close-the-loop prompt at `fix` stage |
| Keep context right-sized | Context-pressure events, giant pasted dumps | Context discipline guideline; summary-before-paste habit |
| Change one thing, check one thing | Multi-change episodes with mixed failures | Small-change guideline with worked examples |
| Say what done looks like | Thin spec depth at build start | Acceptance-criteria template at `plan` stage |
| Escalate ambiguity early, not late | Long struggling episodes before clarification | Escalation guideline; early-question encouragement |
| Reuse what worked last time | Repeated reinvention of solved patterns | Memory proposal surfacing prior successful episodes |
| Protect sensitive context | Sensitive material in prompts, unapproved tools | Responsible-practice guideline (high enforcement) |

## Guardrails

- Assistance targets patterns, never single mistakes. One bad
  episode is Tuesday. Four matching episodes are a pattern.
- Every suggestion links to the person's own cited evidence.
  Advice without receipts reads as surveillance and will be ignored.
- The person can mute any assistance category. Mutes reduce future
  nudges and are never reported upward as a negative signal.
- Rule proposals follow Sensei governance: triage, human review,
  enforcement level set by approvers. Mandatory enforcement is
  reserved for responsible-practice items (F16) only.
- Effectiveness is measured Sensei-style: does the friction tag
  decline after the guideline lands? Guidelines that do not move
  the number are retired through the normal memory flow.
