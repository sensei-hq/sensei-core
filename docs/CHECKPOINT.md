# CHECKPOINT — 2026-12-04: S9 cut — steps 1–2 done (templates, workflows), dry run green

**Goal (user):** working sensei-core, sensei and dōjō with relay gone; push; THEN relay
separately. Relay folder (`~/Developer/sensei-hq/relay`) only HOLDS moved code; its `docs/`
is the user's — untouched.

**Done (develop, lane step8-indexer):**
- Step 1: `scripts/split/templates/{core,sensei,dojo}/` — Makefile, README, CLAUDE.md
  (shared `hard-rules.md`); dōjō `deps.env` + `scripts/fetch-deps.sh` (packages + core,
  pinned or linked) + `make deploy-prod` (no hosted CI: private); core LICENSE + `release-core`.
- `export.py`: overlays templates, narrows shared guard data per repo, relinks cross-repo doc
  links to GitHub, applies `[edits.<repo>]` cut edits (core: ratchet ts 0, module heads (4,4)).
- Cross-repo reads fixed (red→green each): template fingerprint hashes its own tree;
  `SENSEI_APP` (Jira script); `--app` (shared-js-specs); `SENSEI_FRONT_ENDS` (indexer web
  corpus); plugin-hook + skip-connect checks moved to `senseid/tests/shipped_plugin.rs`;
  fabrication scan skips linked roots; `CORE_DIR` links a local core as `.core`.
- Step 2: rust.yml / coverage.yml / release.yml for sensei: `.github/actions/core-access`
  (deploy key, pinned host key), `.core` schema for the test DB, no Rust cache (core source),
  dōjō deploy jobs out of release.yml.

**Dry run** (`scratchpad/dry-split.sh <dir>`; template DB `sensei_test_drysplit`):
sensei — test-fast, 3,535 app, 979 Rust, app-check 0 errors; dōjō — test-fast, 2,311,
svelte-check 0, ci-db 85 SQL files in sync; core — 4,511/7 before the moves (re-run pending).

**Next:** core full suite green in a fresh export → step 3 (core cut commit + tag
`core-v0.28.2`, ASK first) → 4 deploy key (`CORE_DEPLOY_KEY`) → 5 dōjō repo → 6 push fresh
sensei history → 7 review + flip public (ASK) → 8 rename/repair.

**Open:** `sensei-hq/sensei` already holds `feature/windows-distribution` (a collaborator's
push, Dec 3; full private history, employer emails) — must be deleted before public (ASK).
`feature/windows-*` branches in sensei-core need re-cutting after the split. sensei has no
dbd-pin guard of its own yet (rust.yml vs Cargo.toml dbd-core).

**Kept (user rulings):** relay columns/enum values on host tables, billing seat count +
copy, dōjō-schema relay tables. Lessons: never pipe `git commit`; commit from the full index.
