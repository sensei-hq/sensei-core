# Checkpoint (current)

**Slice:** Batch 1 SHIPPED — v0.29.1 tagged + installed (`sensei --version` = 0.29.1).

**Done (merged + released):**
- sensei PR #27 (`fix-core-dir-detection`): test rule keying on `database/design.yaml`; `make test-fast`, clippy, fmt, `bun run check` green.
- core PR #6 (`add-hosted-ci`): first hosted Rust CI (lint + `test-fast`, now green on GitHub); `dbd_pins` inventory; `serde_json 1.0.157`; `rg`; detached-aware lane test.
- PR #28 → main → `make release` v0.29.1 (tag, dmg, installed). Closed 4 issues: sensei #12/#13/#2, core #3.

**Remaining (Batch 2 — install blockers):** #7 host login check, #8 remedy text, #9 doctor 503 message, #4 wizard Next, #11 Linux workspace window, #6 `[patch]` lockfile guard. Plan: 2 OpenSpecs (core foundation helper + sensei wiring), depth review each, red→green, PRs, patch release.

**Next command:** inspect bootstrap/foundation health code, then `openspec new change` (one per repo).

**Open:** website PR #42; branch protection on core main (lint+test required); Batch 3 = relay/prod-e2e.

**Known broken:** nothing verified. Untracked remnants stashed (`monorepo remnants for bump`) + `dojo/` moved to `/tmp/sensei-dojo-remnant`.
