# Proposal: guideline-workflow-rules — issue-first git-flow as a default rule, composable atomic actions

## Why

Agentic work in Sensei currently starts ad hoc: fixes are made
directly wherever the checkout happens to be (often `main`), untracked
by any issue, in whatever branch or worktree shape the operator
remembers, and land without a defined close-out. The process that
works —

1. confirm the work,
2. create/find its issue,
3. record the design with the configured spec tool (OpenSpec by
   default) and depth-review the requirement + spec before building,
4. branch from `develop` in a dedicated worktree (git flow),
5. resolve and fix there, gates green,
6. adversarially review the implementation before merge,
7. commit, open a PR, land under a configured approval mode,
8. close the issue and prune branch + worktree —

exists only as operator habit. It should be a sensei guideline rule,
shipped in the default ruleset, expressed as configurable atomic
actions so each ACP/user workflow can override the pieces (issue
tool, flow shape, gates, approvals) without forking the process.

Two related frictions ride along:

- **Command permissions.** Build/check/test runs during unattended
  agent work repeatedly stop on permission prompts. There is no
  configured middle ground between "prompt every time" and "never
  ask": it should be a mode — unattended allowlist, relay-surfaced
  approval, or prompt-per-command.
- **PR approval overhead.** For a single-person team, a separate
  approver on every PR is pure process overhead; for a team it is the
  control that matters. Approval mode must be configuration, with
  solo self-approval the default for a one-person team and
  separate-approver the default elsewhere. "Never merge on red"
  (existing default-process rule 2) applies in both modes.

## What Changes (this slice)

1. **Shipped default rules** — six rules appended to the
   `default-process` constitution pack (ordinals 13–18): track
   confirmed work as an issue first; branch from develop in a
   worktree (git flow); land by commit + PR under the configured
   approval mode, then close and prune; record non-trivial designs
   with the spec tool the workflow names (OpenSpec by default; ADR,
   RFC/design doc, or issue-only where configured); depth-review
   the requirement and spec before building; and adversarially
   review the implementation before merge — the two reviews run
   through sensei review skills/agents independent of the
   implementer, depth scaled by the existing review risk class.
2. **Design** (`design.md`) — the atomic action catalog, workflow
   composition and override precedence (user config > per-ACP
   workflow > default constitution), the PR-approval and
   command-approval config modes, and the relay approval surfacing
   sketch. Implementation tasks are listed; the executor, config
   plumbing, and relay items land in follow-up slices.

## Non-goals

- No executor in this slice: rules + design only.
- No change to merge policy itself: "never merge on red" and
  "a human reviews AI-written code" (default-process rules 2–3)
  already govern; rule 15 references the configured approval mode
  instead of weakening them.
- No hosted issue-tracker choice is baked in: the workflow names a
  tool per ACP/user (the default process only requires that some
  tracker is used).
