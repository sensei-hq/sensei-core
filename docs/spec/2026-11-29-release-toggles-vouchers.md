# Release toggles + billing controls + vouchers — spec (#549)

V1 ships minimal-complete; later releases expose more. Toggles are
module-grain (coarse by decision, e.g. an assistants bundle and a
diagrams bundle), product-owned, and enforced per surface. Billing
controls gate paid modules; vouchers grant time-boxed plan windows for
evaluation and partners.

Decisions (reviewed 2026-11-29): v1 = P0 epics complete; module grain;
time-boxed voucher grants; signed manifest (option A) + dojo push-down
for early access.

## Module map (confirm in review)

| Module | Contains | v1 |
|---|---|---|
| relay-crews | local crews, queue, runs, gate | ON |
| transcript-capture | hook stream, adapters, corpus | ON |
| code-indexing | watcher, scan, roots, identifiers | ON |
| install-health | bootstrap, health, remedy, doctor | ON |
| dojo-connection | sign-in, personas, memberships | ON |
| dojo-sync | sync engine, outbox, status | ON |
| assistants | ACP detect/configure, marketplace plugins, skills, commands, agents | ON (Muse + Claude paths) |
| code-search | symbol/callers/callee/MCP search | ON |
| diagrams | code-map, lenses, schema/ER views | OFF |
| trackers | boards, sprints, tickets, delivery, forge | OFF |
| metrics-health | ratings, 0–100, targets, gates | OFF |
| relay-remote | dojo relay supervision, realtime, push | OFF |
| workspaces | workspace window, filing | OFF |
| observatory | today/sessions/activity/insights | OFF |
| settings | preferences window extras | PARTIAL (General/Assistants/Inference only) |
| billing | plans, seats, metering UI | OFF (controls still ship, see below) |
| governance | policies, rule packs, audit | OFF |
| libraries | manifests, discovery, docs | OFF |
| patterns | catalog, import-as-rule | OFF |
| memory | learnings, share review, rungs | OFF |
| inference | local models, gateway, budgets | OFF |
| rules | rule checker, violations | OFF |
| releases | DORA, CI puller, deployments | OFF |
| windows | native Windows support | OFF |

OFF = routes hidden, MCP tools unlisted, daemon endpoints 404-with-code
(not silent), upgrade paths documented per module.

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
- **Local override (sensei only)**: explicit config key + startup log +
  UI badge ("modified toggles"). Documented power-user path, never
  silent. Direct DB edits are possible and pointless — the manifest,
  not the DB, is authoritative locally.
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

## Slices

1. Registry + manifest + daemon enforcement (verify, 403 code, tests).
2. Dojo push-down + early access + app/dojo gating + override UX.
3. Billing controls + voucher tables/routes/redeem + metering read.
