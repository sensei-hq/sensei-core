# 01 — Generic skill facets and application levels

## Principle

A facet is one observable capability in AI-assisted work. A level says
how the person applied that capability in real episodes. Facets and
levels are generic. They apply to any knowledge worker who works
through an assistant, in any domain, at any seniority.

## Application levels

| Level | Name | Meaning in one line |
|---|---|---|
| L1 | Sequence and deliver | Handles several related items, mostly in sequence, verifies each output before use |
| L2 | Orchestrate in parallel | Runs items and AI engines deliberately in parallel, integrates and reconciles the results |
| L3 | Adapt and assure | Reconfigures under change and uncertainty, designs the evaluation, sets reusable approaches for others |

These names come from the source progression workbook. They describe
application style only. They carry no external organisational meaning.

## Lifecycle stages

Every scored episode carries one stage. Stage coverage matters as
much as level, because a person cannot demonstrate a facet at a stage
their work never visited.

`explore` → `analyze` → `plan` → `build` → `verify` → `fix` → `operate`

These are the stages already defined in Sensei's `work_stage` enum.
Sensei also records whether the stage was declared by the person or
inferred by the analyzer. Declared stages carry more weight.

## Core facets (from the source workbook, generalised)

| # | Facet | What it covers |
|---|---|---|
| F01 | Sequencing and orchestration | Ordering work, running items in parallel, managing dependencies and integration points |
| F02 | Core depth | Applies core principles independently, explains why, adapts when standard methods break down |
| F03 | Breadth and system comprehension | Domain language, adjacent concepts, dependency and impact understanding, knowing when to involve a specialist |
| F04 | Complexity handling | Works from clear scope up to novel, interconnected problems with material consequences |
| F05 | Judgment and independence | Decides within boundaries, resolves trade-offs, knows when to proceed, seek review, or escalate |
| F06 | Execution craft | Does the underlying work to standard, including stepping in directly where AI output is weak |
| F07 | AI direction | Gives intent, context, constraints, and acceptance criteria; assigns engines; sets checkpoints |
| F08 | AI output evaluation | Verifies AI output against requirements and sources, catches omissions and unsupported claims, confirms fixes |
| F09 | Automation leverage | Selects and combines tools and workflows, measures net benefit after review and rework |
| F10 | Innovation | Frames concrete problems, tests alternatives, decides on measured evidence whether to adopt |
| F11 | Communication clarity | Writes actionable instructions and handoffs, makes trade-offs explicit, confirms shared understanding |

## Added facets (assumed in the sources, never named as dimensions)

The source workbooks assume these capabilities everywhere but never
score them. Each addition below cites where it hides in the sources.

| # | Facet | Where it was hiding | Why it must be scored separately |
|---|---|---|---|
| F12 | Problem framing and decomposition | Top-ranked learning topics (specification, problem-solving) | Sequencing assumes the problem is already framed. Framing errors surface later as rework and spec deviation |
| F13 | Intent and assumption handling | Relationship responsibilities (listen, clarify, confirm) | Unstated constraints and silent assumptions are the largest unstated driver of correction loops |
| F14 | Debugging and root-cause reasoning | Core engineering learning list | Fix-stage behaviour differs sharply from build-stage craft and needs its own signal set |
| F15 | Cost and resource calibration | AI learning list (cost-aware usage, productivity measurement) | Token waste, context dumping, and retry storms are observable and expensive, and invisible in F09 |
| F16 | Responsible practice | Compliance responsibilities and AI security learning topic | Approved-tool use, data protection, and IP caution never appear in the 11 dimensions, yet failures here are the costliest |
| F17 | Learning agility | Personal effectiveness list; Sensei already labels principle-setting turns | Whether a correction changes future behaviour is the single best predictor of improvement speed |

## Outcome lens (not a facet)

Productivity is reported beside the facets, never inside them:
output to accepted standard, reliability against commitments, speed
to verified result including review and rework, quality on first
pass, and reuse by others. A person can show high skill application
with low measured output when the work itself was capped, delayed,
or low-value. Mixing the two would punish exactly those people.

## What a facet level does not mean

- It does not mean the person cannot do more. It means the observed
  episodes demonstrated that level. See the coverage rules in doc 02.
- It does not transfer automatically across domains. Depth and
  breadth are domain-bound. Levels are reported per person across
  all observed work, with domain context kept in the evidence links.
- It does not rank people against each other. Cross-person
  aggregation is out of scope for this design.
