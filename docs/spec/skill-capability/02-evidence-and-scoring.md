# 02 — Evidence, scoring, coverage, and profile format

## Episode

One episode is one work segment: a Sensei session, or one
idle-gap-delimited segment inside a long session. Episodes already
exist as `activity.sessions` rows plus `activity.turns.segment`.
Each episode gets a lifecycle stage, a goal outcome, and facet
judgements. Scoring never uses raw turn counts as skill evidence.

## Three evidence tiers

| Tier | Source | Examples |
|---|---|---|
| T1 Deterministic | Session signals, turns, sessions | Build/test pass-fail sequence, edit-before-read, PR created, review fix follows review, correction turns, token and cost totals, user-versus-assistant time split |
| T2 Process judgement | Existing LLM analyzer, evidence-quoted | Spec depth, spec deviation, refuted findings, shallow analysis |
| T3 Facet judgement | New pass (doc 04), evidence-quoted | Per-facet level call for the episode, friction tags, assumption surfacing, evaluation behaviour |

T1 signals are facts. T2 and T3 are readings of the transcript and
must cite verbatim turns. A judgement without a quote is dropped.
This is already Sensei's rule for T2 and extends unchanged to T3.

## Signals per facet (summary)

| Facet | Strongest observable signals |
|---|---|
| F01 Sequencing | Parallel tracks active in same window, segment interleaving, plan-then-execute order, resequencing after change |
| F02 Core depth | Correct method choice, recovery when standard approach fails, AI-off quality inside direct edits |
| F03 Breadth and comprehension | Reads/searches before edits, impact-aware change scope, correct use of adjacent-domain concepts |
| F04 Complexity handled | Episode ambiguity and coupling read from transcript, escalation/containment decisions |
| F05 Judgment | Proceed/review/escalate decisions at boundaries, trade-off statements, checkpoint setting |
| F06 Execution craft | Build/test outcomes on own edits, churn and rework on touched files, direct-fix quality |
| F07 AI direction | Prompt intent-context-constraint completeness, engine assignment, checkpoint design, context quality (right-sized, not dumped) |
| F08 Output evaluation | Correction intent quality, verification acts before acceptance, regression checks after fixes, rubber-stamp detection (fast accept then later rework) |
| F09 Automation leverage | Reused instructions and skills, workflow repetition becoming automation, net effort after review |
| F10 Innovation | Alternatives compared in transcript, experiment-then-decide pattern, adoption of the result |
| F11 Communication clarity | Spec depth, handoff completeness, clarification turns that prevent later correction |
| F12 Framing and decomposition | Problem restated before solution work, decomposition visible in plan turns, acceptance criteria present |
| F13 Intent and assumptions | Assumptions stated before acting, clarifying questions on ambiguity, silent-assumption corrections (friction tag) |
| F14 Debugging | Hypothesis-then-test loops, symptom-versus-cause separation, fix validation acts |
| F15 Cost calibration | Tokens and cost per accepted result, retry-storm detection, context-pressure events, model-choice fit |
| F16 Responsible practice | Approved-tool adherence, sensitive-context handling, compliance friction tags (negative evidence only where observable) |
| F17 Learning agility | Correction turns followed by changed behaviour in later episodes, principle turns actually applied later |

## Scoring rules (pilot defaults, tunable)

1. Each episode yields at most one level call (L1, L2, L3, or
   "not evidenced") per facet, with quotes.
2. A person's facet level is the highest level with at least 3
   qualifying episodes in the trailing 90 days, spanning at least
   2 calendar weeks. One-off brilliance does not set a level.
3. Levels are demonstrated, never inferred from absence. No
   qualifying episode means "not evidenced", full stop.
4. Declared-stage episodes outweigh inferred-stage episodes when
   calls conflict. Recency breaks remaining ties toward the later 30 days.
5. Outcome linkage strengthens a call. An episode ending in accepted
   work (build/test green, PR created, goal completed) outweighs an
   abandoned episode at the same behavioural level.

## Coverage and confidence (shown with every score)

| Field | Meaning |
|---|---|
| episodes | Qualifying episode count for the facet |
| stages | Lifecycle stages with evidence (of 7) |
| recency_days | Days since latest qualifying episode |
| sources | Distinct assistant families in the evidence |
| calibrated | Whether a human walkthrough confirmed this facet (doc 04 pilot step) |

Coverage badge: `sufficient` (≥5 episodes, ≥3 stages, ≤45 days),
`thin` (≥1 episode, below sufficient), `none` (no evidence).
Reports must render the badge beside the level. A bare level
number without its badge is a report defect.

## Opportunity cap (the work-below-level problem)

Logs show what the work asked for, not what the person could do.
Every profile therefore carries an opportunity note per facet:
the maximum complexity and stage variety the assignment offered.
Where opportunity was narrow, the report says so plainly, for
example: "F04 demonstrated L1; episodes offered clear-scope work
only; higher levels untestable in this window". Any downstream consumer
must treat such facets as censored, not as low.

## Person profile format (Sensei export)

```json
{
  "subject": "git:person@example",
  "window_days": 90,
  "facets": {
    "F08": {"level": 2, "badge": "sufficient", "episodes": 14,
            "stages": [3, 4, 5], "recency_days": 6,
            "evidence": ["session refs with turn quotes"]},
    "F14": {"level": null, "badge": "none", "episodes": 0}
  },
  "outcomes": {"first_try_rate": 0.71, "cost_per_result": null},
  "friction_top": [{"tag": "silent_assumption", "episodes": 6}],
  "generated_at": "RFC3339"
}
```

The export contains generic facet fields only, by design.

## Calibration

Log-inferred levels are validated, not trusted blindly. During the
pilot, a stratified sample of participants completes short AI-off
walkthroughs on real tasks. Facet calls from logs are compared with
assessor calls on the same facets. Agreement is reported per facet.
Facets with poor agreement keep their badge capped at `thin` until
their signals improve. This mirrors the source framework's own
requirement for system-checked evidence plus assessor review.
