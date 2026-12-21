# Design: guideline-workflow-rules — the confirmed-work process as composable atomic actions

## Decision summary

Ship the process as six `default-process` constitution rules
(ordinals 13–18, this slice), and design its execution as a small
catalog of **atomic actions** composed into a **workflow** the user
or an ACP (assistant coding platform) definition can override
piecemeal. Defaults encode the git-flow process; overrides change
tools and modes, never the need for an issue, a branch off
`develop`, green gates, and close-out.

## The default process (rules 13–16)

1. **Issue first** (13): confirmed, untracked work gets an issue
   before branching; the issue id is referenced by branch, commits
   and PR.
2. **Record the design** (16): non-trivial work records its design
   with the configured spec tool before/alongside branching —
   OpenSpec (`openspec/changes/<slug>/`, the sensei repos' default),
   ADR, RFC/design doc, or issue-only, per workflow config. Trivial
   fixes skip the artifact; issue + PR carry them.
3. **Depth-review before you build** (17): the requirement + spec
   get a depth review through sensei review skills/agents
   independent of the implementer, depth scaled by review risk
   class. Findings resolve in the spec (or accepted risks land on
   the issue) before implementation starts.
4. **Branch from develop in a worktree** (14): short-lived git-flow
   branch + one worktree per task; `main` stays releasable; parallel
   tasks never share a checkout.
5. **Implement + gates**: resolve and fix in the worktree; the
   repo's gates run green.
6. **Adversarial review before merge** (18): the sensei adversarial
   review (review skill + agents, independent of the implementer,
   depth from `resolve_risk_class`) runs over the implementation;
   approve-class changes demand the full multi-agent pass plus
   human sign-off. Findings fix, or accepted risks record on the PR.
7. **Land, close, prune** (15): commit, PR to `develop`, land under
   the configured approval mode; on merge, close the issue and
   prune branch + worktree.

Order note: rules 16–18 are numbered after 15 in the pack
(append-only seed convention) but sit at steps 2, 3 and 6 in the
executed sequence.

## Atomic action catalog

Each action is independently executable, idempotent where the
underlying tool allows, and owns exactly one side effect. A workflow
is an ordered composition of actions with per-action config; this
catalog is the vocabulary ACP workflows and user configs compose
from — new workflows pick actions and settings, they do not fork
the process.

| Action | Side effect | Key config |
|---|---|---|
| `issue.ensure` | Find-or-create the tracking issue for confirmed work | `issue_tool`: `gh` (default), `jira`, `manual`, …; search-before-create query |
| `spec.record` | Record the design artifact (or explicitly skip for trivial work) | `spec_tool`: `openspec` (default), `adr`, `design-doc`, `issue-only`, `none`; artifact location/template |
| `review.depth` | Depth-review the requirement + spec before building, via sensei review skills/agents independent of the implementer | `review_depth`: `required` (default for non-trivial) \| `advisory` \| `off`; depth from review risk class |
| `branch.create` | Create the git-flow branch from `develop` | `base`: `develop`; naming scheme (e.g. `feature/<slug>`, `fix/<slug>`) |
| `worktree.add` | Create the task's worktree for parallel isolation | worktree location convention; one-per-task |
| `gates.run` | Run the repo's verification gates | gate command list (repo Makefile/CI entry points) |
| `review.adversarial` | Adversarially review the implementation before merge, via sensei review skill + agents independent of the implementer | `review_adversarial`: `risk-scaled` (default: `resolve_risk_class` depth; approve-class always full pass + human sign-off) \| `required` \| `advisory` \| `off` (never for approve-class) |
| `command.approval` | Decide whether a shell command may run unattended | `mode`: `allowlist` \| `inbox-approve` \| `prompt`; allowlist prefixes |
| `commit.create` | Commit the change on the task branch | message conventions; issue reference |
| `pr.open` | Open the PR against `develop` | `pr_approval`: `solo` \| `separate` (see below) |
| `issue.close` | Close the issue on merge | — |
| `worktree.prune` | Delete merged branch + worktree | only after merge; never prune unmerged |

Guards that are **not** actions (existing constitution rules keep
them regardless of workflow): never merge on red (rule 2), a human
reviews AI-written code (rule 3) — rule 15's approval mode defines
*which* human/role satisfies review, it does not waive it.

### Review gates are blocking actions

`review.depth` and `review.adversarial` are actions with gate
semantics, executed by sensei skills/agents — the `/sensei:review`
skill family and the review agents libraries declare
(`list_library_agents`), with depth set first by `resolve_risk_class`
and per-class models from `routing.risk_models`:

- **Depth review (pre-work):** reviewers are independent of the
  implementer-to-be. Output is findings against the requirement +
  spec; the workflow proceeds only when findings are resolved in
  the spec or recorded as accepted risks on the issue. Depth scales
  with blast radius — schema/governance/auth-class specs get the
  approve-level pass (the risk gate's top class), trivial fixes get
  the auto pass (may skip the heavy review).
- **Adversarial review (pre-merge):** reviewers are independent of
  the implementer and actively try to falsify the implementation
  (failure modes, edge cases, spec deviations). `approve`-class
  changes (identity/auth/money/secrets/schema/governance) demand
  the full multi-agent pass + human sign-off and are never
  auto-merged — `solo` PR mode does not waive this. Other classes
  scale by risk (`review` = standard pass, `auto` = may skip the
  heavy pass). Findings fix, or accepted risks record on the PR,
  before landing.

Independence is the load-bearing property: the implementing agent
never reviews its own work as the gate of record. Where an ACP
cannot spawn independent reviewers, the workflow records a
self-review against the same skill checklist and marks it
self-reviewed — visible, never silently equivalent.

## Composition and override precedence

Per-ACP workflows (e.g. the workflow bound to a workspace's
`preferred_acp`, or a user's own ACP definition) override the
default process piecemeal:

```
resolved workflow = default (constitution rules 13–16 + defaults below)
                  ⋙ ACP workflow definition (tool choices, modes, gates)
                  ⋙ user config (sensei.config `workflow.*` keys)
```

Later layers win per-key; unspecified keys fall through. Shipping
defaults:

- `workflow.issue_tool = gh` — find-or-create via `gh issue`; other
  tools (or `manual`: the agent drafts, the user files) plug in
  behind the same action.
- `workflow.spec_tool = openspec`; alternatives `adr`,
  `design-doc`, `issue-only`, `none`. A repo without an
  `openspec/` tree resolves to `design-doc` unless configured.
- `workflow.flow = git-flow` (branch from `develop`, PR back to
  `develop`); `trunk-direct` is available for repos that land on
  trunk — the actions are the same, the base/target differ.
- `workflow.parallel = worktrees` (vs `shared-checkout`).
- `workflow.pr_approval = solo` — see below.
- `workflow.command_approval = inbox-approve` with an unattended
  allowlist — see below.
- `workflow.review_depth = required` (non-trivial work; trivial
  fixes resolve to the risk gate's auto pass).
- `workflow.review_adversarial = risk-scaled` (approve-class always
  full adversarial pass + human sign-off, in every mode).

## PR approval mode (`workflow.pr_approval`)

- `solo` (**default**): the author may approve and merge their own
  PR. For a single-person team a separate approver is pure overhead;
  the review record is the PR + gate output. "Never merge on red"
  still applies, and approve-class adversarial review + human
  sign-off (rule 18) is not waived by this mode.
- `separate`: a non-author approver is required before merge.
- `required-checks-only` (future): merge allowed once gates pass,
  no approval artefact — explicitly weaker than `solo`'s recorded
  self-review; not a shipping default.

The mode is user/ACP config, never inferred from team size by the
agent: the default pack only states that *a* configured mode
governs, with `solo` as the shipped default.

## Command approval (`workflow.command_approval`) — unattended execution without blanket trust

Build/check/test runs during agent work must not stop on a
permission prompt every few invocations, and must not become
blanket unattended shell either. Three modes, resolved per command:

1. `allowlist` — command prefixes the user has pre-approved
   (the shipped defaults cover the repo's own verification
   surface: `cargo build|check|test|clippy|fmt`, `make` gate
   targets) run unattended. Everything else falls through to the
   next mode. The OS sandbox still applies; allowlisting removes
   the *prompt*, not the sandbox.
2. `inbox-approve` — anything not allowlisted, and anything the
   sandbox would escalate, is surfaced as a relay approval item
   (the relay's existing plan-approval / in-review pattern): the
   user approves or denies in the relay interface, the blocked task
   resumes. No terminal-attached prompt, no polling.
3. `prompt` — prompt-per-command in the agent host (today's
   behaviour), kept for users who want it.

Recommended shipping default: `allowlist` (build/check/test/gates)
+ `inbox-approve` (everything else). Fully unattended
(`allowlist` = `*`) is available as an explicit user choice, never
a default.

## Relay surfacing sketch (follow-up slice)

- A blocked command becomes a relay task in `in_review`-style
  awaiting-approval state carrying: argv, cwd, requesting task/ACP,
  and the action that needed it (`gates.run`, `commit.create`, …).
- Approve/deny is one relay decision; the originating agent task
  resumes with the verdict. Denial is a first-class outcome the
  workflow records (the action fails visibly, never silently
  skipped — the fabrication-gate philosophy applied to approvals).
- Relay approval items are themselves auditable history: who
  approved what, when — the same record `pr_approval` produces for
  merges.

## Rollout

This slice ships rules 13–18 only. Follow-ups (tasks.md): config
keys + resolution, the action executor (subprocess-backed:
`gh`, `git worktree`, gates; review actions dispatching sensei
review skills/agents with recorded verdicts), `sensei workflow`
CLI to inspect/initialise a workflow, and relay approval items.
Each lands on its
own develop branch/worktree/PR under this process — including its
own `issue.ensure` tracking.
