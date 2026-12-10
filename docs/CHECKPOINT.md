# Checkpoint (current)

**Slice:** skill-capability design committed (docs only, no code yet).

**Done:** sensei-core `b98d5a9a` — `docs/spec/skill-capability/` (facets F01–F17, evidence-quoted scoring + coverage badges, gap→guidance, B1–B6 build plan, sync requirements, scope audit, 12-week pilot runbook). sensei app `2b9d99594` — `docs/design/skill-capability-surfacing.md`. Pre-commit fast tests green in both repos. Band mapping experiment stays outside both repos (restructure folder, doc 05).

**Remaining:** B1 facet-pass writer (`session_facets`/`session_facet_tags` have no writer yet), B2 facet judgements, B3 deterministic signals, B4 derived profile + sync, B5 gap assistance, B6 pilot ops. App surfacing after core B4 export exists.

**Next command:** `cd ~/Developer/sensei-hq/sensei-core && cargo test -p senseid --lib` (baseline green), then red test for the B1 facet writer per `docs/spec/skill-capability/04-build-plan.md`.

**Open:** pilot facet/friction vocabulary freeze; transcript retention window value for pilot subjects. Band D settled D1 Principal Architect / D2 Technology Leader (org-wide) — Track 2 only, never Sensei.

**Known broken:** nothing verified broken. Known gap: facet tables unwritten (B1 addresses).

**Slice:** Batch 1 SHIPPED — v0.29.1 tagged + installed (`sensei --version` = 0.29.1).

**Done (merged + released):**
- sensei PR #27 (`fix-core-dir-detection`): test rule keying on `database/design.yaml`; `make test-fast`, clippy, fmt, `bun run check` green.
- core PR #6 (`add-hosted-ci`): first hosted Rust CI (lint + `test-fast`, now green on GitHub); `dbd_pins` inventory; `serde_json 1.0.157`; `rg`; detached-aware lane test.
- PR #28 → main → `make release` v0.29.1 (tag, dmg, installed). Closed 4 issues: sensei #12/#13/#2, core #3.

**Remaining (Batch 2 — install blockers):** #7 host login check, #8 remedy text, #9 doctor 503 message, #4 wizard Next, #11 Linux workspace window, #6 `[patch]` lockfile guard. Plan: 2 OpenSpecs (core foundation helper + sensei wiring), depth review each, red→green, PRs, patch release.

**Next command:** inspect bootstrap/foundation health code, then `openspec new change` (one per repo).

**Open:** website PR #42; branch protection on core main (lint+test required); Batch 3 = relay/prod-e2e.

**Known broken:** nothing verified. Untracked remnants stashed (`monorepo remnants for bump`) + `dojo/` moved to `/tmp/sensei-dojo-remnant`.

## Parallel slice — dōjō log ingestion (core PR #8, sensei PR #30)
**Done:** session reuse (844aaae9; was a refresh per dōjō call), D5 register only a changed
offer (6e0869b4), rules pull 300 s → 3600 s (sensei 284b03bf). Daemon signed out of cloud
dōjō (logs → 0); 60k revoked auth.refresh_tokens deleted.
**Remains:** merge #8 → `make release-core` → sensei pin bump + #30 → release → install.
**Note:** engine suite needs `SENSEI_FRONT_ENDS` (e.g. `../sensei-shell/app`);
`a_live_edit_reaches_the_queue…` is timing-flaky under the full serial run.
