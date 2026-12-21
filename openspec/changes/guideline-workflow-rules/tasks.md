# Tasks: guideline-workflow-rules

## This slice (rules + design)

- [x] Append rules 13–18 to the `default-process` constitution pack
      (`database/import/staging/rule_pack_rules.jsonl`): issue-first,
      git-flow branch/worktree from develop, commit+PR with configured
      approval then close-and-prune, spec-tool recording (OpenSpec
      default, alternatives configurable), depth review of
      requirement + spec before building, adversarial review of the
      implementation before merge (sensei skills/agents, risk-scaled).
- [x] Update `default-process` pack summary + `modified_at` so the
      timestamp-guarded import carries the change.
- [x] Update the constitution rule-count assertion (21 → 27) in
      `pack_resolution_tests`.
- [x] This openspec change: proposal, design (atomic action catalog,
      composition/override precedence, PR-approval and
      command-approval modes, relay surfacing sketch), spec delta.

## Follow-ups (each its own develop branch + worktree + PR)

- [ ] Config resolution: `workflow.*` keys (`issue_tool`,
      `spec_tool`, `flow`, `parallel`, `pr_approval`,
      `command_approval`) with precedence user config > ACP
      workflow > shipped defaults; expose the resolved workflow.
- [ ] Atomic action executor (engine): `issue.ensure` (find-or-create
      via the configured tool), `spec.record`, `review.depth` +
      `review.adversarial` (dispatch sensei review skills/agents
      independent of the implementer; depth from `resolve_risk_class`;
      verdicts recorded on issue/PR; findings block progression until
      resolved or recorded as accepted risks), `branch.create`,
      `worktree.add`, `gates.run`, `commit.create`, `pr.open`,
      `issue.close`, `worktree.prune` — subprocess-backed, idempotent,
      each behind the existing failure-surfacing conventions.
- [ ] CLI: `sensei workflow show|init` to inspect and scaffold a
      user/ACP workflow override.
- [ ] Relay command approvals: blocked commands become relay
      approval items (approve/deny in the relay UI, task resumes);
      unattended allowlist for build/check/test/gate commands.
- [ ] ACP workflow bindings: per-ACP workflow definitions resolved
      through the workspace's `preferred_acp` (and user ACP
      definitions), overriding defaults piecemeal.
- [ ] Filing the tracking issues for the above (core + sensei) once
      `gh` auth is available in the working environment.
