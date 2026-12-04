# CHECKPOINT — 2026-12-03: relay removed from core, sensei and dōjō (steps 1–3, local)

**Goal (user):** working sensei-core, sensei and dōjō with relay gone; push; THEN build relay
separately. The relay folder (`~/Developer/sensei-hq/relay`) only HOLDS the moved code: 346 bound
files + the preview rig, the dōjō inbox, Web Push, finding classes (`IMPORTED-FILES.txt`); it
need not build. Its `docs/` is the user's — untouched.

- On develop (`056d47da1`): S1–S4, S5 seams E1–E3, E6–E8 (add-on registry, MCP forwarding,
  `/api/addons` + rail, `/hook/gate` deciders, nudge providers, entitlement).
- Local, not pushed (develop + this lane): step 1a/1b (daemon, MCP, CLI, engine, model,
  protocol, crates relay/relay-store/relay-engine), step 2 (app, `@sensei/state`, dōjō;
  `/you` lands on Workspaces; toggle overrides moved to `/v1/t/{tenant}/toggles/overrides`),
  step 3 (relay/relay_archive schemas out of the design). Ratchet rust 0 / ts 6 / db 27.
- Verified so far: workspace clippy; app check + 3,535 unit; dōjō check + 2,315 unit; fresh
  default-scope deploy; `make ci-dojo-db` in sync, 85 SQL files; SQL plan check 0 failures.
- Running: `scripts/test-affected.py` (full workspace) → scratchpad `s3.log`. Next: green →
  push develop → checkpoint → install (`make crates && make install-service`).

**Kept for now (user rulings):** relay columns + enum values on host tables, the billing seat
count over `dojo.relay_sessions` and its copy (6 TS lines), the dōjō-schema relay tables
(undeclaring them fails `dbd diff --exit-code`; deploys never prune). They leave when relay's
own dbd project adopts them.

**Follow-ups:** workspace constitution has no writer now (relay published it) — a host writer
(`dojo_sync`); Web Push as a dōjō channel (Q3) when the host has a sender; an old daemon calling
`/relay/toggles/overrides` on a new dōjō 404s until it upgrades — deploy them together; then
S9: the cut (sensei public, fresh history; dōjō its own repo; core via git deps).

Lessons: never pipe `git commit` in `&&`; commit from the full index; `dbd diff --exit-code`
reports a managed schema's undeclared tables — keep them declared until another project adopts.
