# CLI Commands · M7

**Plane:** foundation · **Status:** scenarios authored 2026-12-31 (sensei#86) ·
jump to [scenarios](scenarios/cli-flows.feature)

## Purpose

The `sensei` binary is the machine-facing surface: identity (`auth`),
local models, build-output stewardship, self-upgrade, and diagnostics
(`doctor`). This module exists so the command tree is a contract — every
command a user can discover in `--help` has a specified flow, including its
degraded paths (no daemon, no login, unknown model), because those are the
paths users actually hit first.

## In scope / out of scope

- In: `auth status|renew`, `models list|pull|show|remove`, `builds
  status|reclaim`, `upgrade [--check]`, `doctor`, and the rule that global
  flags are never shadowed by workspace-local config.
- Out: daemon HTTP endpoints (their modules own them), and project
  scaffolding — its shipped-binary status is an open decision tracked in
  sensei#86 item 3 and specified as a gap scenario until decided.
