# guideline-workflow

## ADDED Requirements

### Requirement: Confirmed work is tracked as an issue first

When work is confirmed and not already tracked, the workflow SHALL
ensure an issue exists (find-or-create through the configured issue
tool) before branching, and the issue SHALL be referenced by the
branch, commits, and PR.

#### Scenario: New confirmed work has no issue

- **WHEN** a task is confirmed and no existing issue covers it
- **THEN** a new issue is created through the configured tool and
  its reference carried through the branch/PR

#### Scenario: Work is already tracked

- **WHEN** an existing issue covers the task
- **THEN** no duplicate issue is created and the existing reference
  is reused

### Requirement: Work branches from develop in its own worktree

Each task SHALL start from `develop` on a short-lived git-flow
branch with a dedicated git worktree, so parallel tasks never share
a checkout and the main checkout stays releasable.

#### Scenario: Parallel tasks

- **WHEN** two tasks run concurrently
- **THEN** each has its own branch and worktree based on develop

### Requirement: Non-trivial designs are recorded with the configured spec tool

For non-trivial work, the design SHALL be recorded before or
alongside branching using the workflow's configured spec tool —
OpenSpec by default, or ADR, design doc, or issue-only where the
workflow so configures. Trivial fixes SHALL NOT require a design
artifact.

#### Scenario: Default spec tool

- **WHEN** the workflow does not name a spec tool
- **THEN** the design is recorded as an OpenSpec change

#### Scenario: Trivial fix

- **WHEN** the change is a trivial fix with no design surface
- **THEN** no spec artifact is created; issue and PR carry the work

### Requirement: The requirement and spec are depth-reviewed before building

Before implementation starts, the confirmed requirement and its
recorded spec SHALL be depth-reviewed through sensei review
skills/agents independent of the implementer, with depth scaled by
review risk class. Implementation SHALL NOT proceed on findings
that are neither resolved in the spec nor recorded as accepted
risks on the issue.

#### Scenario: Wide-blast-radius spec

- **WHEN** the work touches schema, governance, auth, or similarly
  wide blast radius
- **THEN** the depth review runs at the deepest (approve) level

#### Scenario: Open depth findings

- **WHEN** the depth review returns findings
- **THEN** building waits until each is resolved in the spec or
  recorded as an accepted risk on the issue

#### Scenario: Trivial fix

- **WHEN** the risk class resolves to auto (docs/tests/config-scale
  change)
- **THEN** the heavy depth pass may be skipped

### Requirement: Landing follows the configured PR approval mode

A change SHALL land by commit on its task branch and a PR targeting
`develop`, approved under the configured mode: `solo` (author may
self-approve and merge; the default) or `separate` (a non-author
approver is required). No mode permits merging on red.

#### Scenario: Solo mode

- **WHEN** `workflow.pr_approval` is `solo`
- **THEN** the author may approve and merge their own PR once gates
  are green

#### Scenario: Separate mode

- **WHEN** `workflow.pr_approval` is `separate`
- **THEN** merge waits for a non-author approval

### Requirement: The implementation is adversarially reviewed before merge

Before merge, the implementation SHALL be adversarially reviewed
through sensei review skills/agents independent of the implementer,
with depth set by `resolve_risk_class`. Approve-class changes
(identity/auth/money/secrets/schema/governance) SHALL receive the
full multi-agent adversarial pass plus human sign-off and SHALL NOT
be auto-merged in any approval mode. Other findings SHALL be fixed
or recorded as accepted risks on the PR before landing.

#### Scenario: Approve-class implementation in solo mode

- **WHEN** `workflow.pr_approval` is `solo` and the change is
  approve-class
- **THEN** self-merge still waits for the full adversarial pass and
  human sign-off

#### Scenario: Open adversarial findings

- **WHEN** the adversarial review returns findings
- **THEN** the PR does not land until each is fixed or recorded as
  an accepted risk on the PR

### Requirement: Merge closes the issue and prunes the worktree

After a PR merges, the workflow SHALL close the tracking issue and
prune the task branch and worktree. Unmerged work SHALL NOT be
pruned.

#### Scenario: Merged PR

- **WHEN** the PR merges
- **THEN** the issue is closed and the branch/worktree are removed

### Requirement: Command execution approval is a configured mode

Shell commands needed by the workflow SHALL be governed by
`workflow.command_approval`: allowlisted verification commands
(build/check/test/gates) run unattended; other commands are
surfaced for approval via the relay interface (or prompted, per
mode) rather than blocking on a terminal prompt or running
unattended by default.

#### Scenario: Allowlisted gate command

- **WHEN** a `gates.run` command matches the unattended allowlist
- **THEN** it runs without prompting (OS sandbox still applies)

#### Scenario: Non-allowlisted command in relay mode

- **WHEN** a command is not allowlisted and mode is
  `inbox-approve`
- **THEN** a relay approval item is created and execution waits
  for the user's approve/deny decision
