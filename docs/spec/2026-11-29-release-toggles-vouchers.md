# Release toggles + billing controls + vouchers — spec (#549)

V1 ships minimal-complete; later releases expose more. Toggles are
module-grain (coarse by decision, e.g. an assistants bundle and a
diagrams bundle), product-owned, and enforced per surface. Billing
controls gate paid modules; vouchers grant time-boxed plan windows for
evaluation and partners.

Decisions (reviewed 2026-11-29): v1 = P0 epics complete; module grain;
time-boxed voucher grants; signed manifest (option A) + dojo push-down
for early access.

## Module map (evidence-derived 2026-11-29, replaces the draft below)

Six-surface inventory (app nav, dojo nav, 85 MCP tools, ~200 daemon
routes, marketplace, existing groupings). Verdicts are static-inspection
only — no live runs. V1 column follows the reviewed decision (v1 = P0
epics #551–#556 complete); OFF modules hide nav/routes/tools.

| # | Module | Completion | v1 | Nav impact when OFF |
|---|---|---|---|---|
| M1 | setup-assistants (wizard, ACP detect/configure, roots, scan/index/watcher, transcript readers, catalogue) | PARTIAL ~80% (readers 7/14) | ON | setup wizard + setup nav stay |
| M2 | health-ops (boot gate, /health/logs/upgrade, operations, activity-logs, tasks/queue) | COMPLETE ~95% | ON | health routes + ops section stay |
| M3 | observatory-home (Today, Workspaces, Help, FTR) | COMPLETE ~95% | ON | observatory home stays |
| M4 | relay-runs-autonomy (local crews/queue/runs/gate/playbook, drive, MCP relay/runs) | PARTIAL ~85% (drive off by default) | ON (local only; dojo legs #522–526 stay OFF) | relay sections stay; dojo relay route hidden |
| M5 | code-intelligence (MCP search/patterns, daemon query/review-risk, WS patterns) | COMPLETE ~90% | ON | patterns routes + MCP tools stay |
| M6 | diagrams-codemap (WS + dojo lenses, /api/graph) | PARTIAL ~90% (doc-drift partial) | ON (core feature; doc-drift remainder rides) | WS diagrams + dojo diagrams routes stay |
| M7 | sessions-analysis (sessions, retro/corrections, recall 0.77 vs 0.80) | PARTIAL ~85% | ON | sessions routes stay |
| M8 | learnings-knowledge (learnings/insights/consolidation/share-review, memories, rules/context) | PARTIAL ~90% (org federation parked) | ON with quality bar: reads are real pg-backed queries, but rightness unproven — v1 acceptance is #485 (recall floor) + #569 failure→lesson loop | learnings/insights routes stay |
| M9 | metrics-impact (settings + WS + dojo metrics, impact verdicts) | PARTIAL ~90% | OFF | metrics routes + impact hidden |
| M10 | delivery-trackers (tickets/delivery/integrations, trackers; releases/DORA stub) | PARTIAL ~75% | OFF | tickets/delivery routes hidden |
| M11 | libraries-docs (OBS/WS/SET libraries, /api/libs, MCP library, seed/discover) | COMPLETE ~95% | OFF | libraries routes hidden |
| M12 | instruments-marketplace (instruments, extensions; recommendations endpoint missing) | PARTIAL ~75% | OFF | instruments/extensions hidden |
| M13 | inference-gateway (providers/inference, gateway, MCP gateway) | PARTIAL ~90% | ON (embedded paths; provision 501 by design) | providers/inference stay |
| M14 | governance-scopes (rules ladder, stance, packs, checkers; scopes UI empty) | PARTIAL ~85% | ON | governance routes stay |
| M15 | dojo-collab (auth/nav/you/org/members/teams/integrations, billing UI, sync) | PARTIAL ~75% (no provider, no settings route, sync partial) | ON | dojo nav stays |
| M16 | workflow-commands (24 skills, 26 commands, 14 agents, hooks, MCP state/workspace) | PARTIAL ~85% | ON | commands/skills stay |

OFF = routes hidden, MCP tools unlisted, daemon endpoints 404-with-code
(not silent), upgrade paths documented per module. Epics (#551–#581)
remap under these modules later; suggested seeds: 559/560→M3,
571→M11, 580→M5, relay legs→M4, 522–526→M15-remote.

## Toggle mechanics

- **Manifest**: signed JSON `{ release, modules: {id: {state, since}} }`,
  ed25519; pubkey embedded in daemon + dojo. Shipped with the binary
  and the dojo deploy. Verification failure → fail closed to the last
  good manifest, loudly.
- **Dojo registry**: `dojo.feature_toggles` (module, state, updated_by,
  reason) is authoritative per tenant for dojo surfaces; the release
  manifest seeds defaults at deploy/migrate.
- **Push-down**: enrolled daemons fetch signed per-tenant overrides
  (`{ tenant, modules, expires_at }`) on sync; enables early access for
  trusted clients without a binary release. Offline → last-known-good,
  expiry honored (expired override = manifest default).
- **Local override (sensei only)**: explicit config key
  (`toggles.local_overrides`, JSON `{"module": "on"|"off"}`) + startup
  log + UI badge ("modified toggles"). Documented power-user path,
  never silent. Precedence: manifest < push-down < local. Direct DB
  edits are possible and pointless — the manifest, not the DB, is
  authoritative locally.
- **Push-down persistence**: each verified blob is filed under its
  tenant in daemon config (`toggles.pushed_overrides`,
  `{tenant: blob}`) at apply time; boot re-verifies every entry
  (expiry honored, misfiled blobs rejected). Offline restarts keep
  last-known-good.
- **Enforcement points**: daemon API (403 + `feature_disabled` code),
  MCP tool listing, app route guards + nav, dojo routes + nav.

## Billing controls

- Plan remains the label (`free | team | …`); module access = f(plan,
  toggles, vouchers). Paid modules check entitlement at the same
  enforcement points; denial states name the plan that unlocks.
- Seat metering stays as-is (unique active users, private workspaces);
  billing route surfaces plan + seats + module access in one read.

## Vouchers

- `dojo.voucher_batches` (code prefix, plan grant, window days, max
  redemptions, partner tag, created_by) + `dojo.voucher_redemptions`
  (tenant, batch, redeemed_at, expires_at).
- Redeem: code → tenant plan override for the window (evaluation) or
  partner-tagged grant. One active voucher per tenant (newest wins,
  logged); expiry reverts silently to the base plan.
- Codes are random, single-batch, redemption-count capped; partner
  batches carry the partner tag for reporting. No stacking in v1.
- Operator runbook (v1): mint with
  `select * from dojo.mint_voucher_codes('<batch>', N)` as service_role
  (plaintext returned once — record it then); the tenant admin redeems
  with `POST /v1/t/{origin}/{org}/billing/redeem {"code"}`. No mint
  route until a platform-admin concept exists to gate it on.
- Readings: expiry falls back to the older live grant when one exists
  (newest-unexpired), else the base plan; manual toggle rows beat a
  voucher grant; the billing screen shows a live grant as a Pro
  evaluation with its end date. A redeem form on that screen is a
  follow-up — the route is the v1 path.

## Slices

1. Registry + manifest + daemon enforcement (verify, 403 code, tests).
2. Dojo push-down + early access + app/dojo gating + override UX.
3. Billing controls + voucher tables/routes/redeem + metering read.
