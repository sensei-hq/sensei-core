# Checkpoint (current)

**Slice:** Batch 1 — stabilize + core-detection fix + hosted CI.

**Done (pushed, PRs open):**
- sensei `fix/phase0-stabilize` → PR #27: OpenSpec root init + `fix-core-dir-detection` (proposal/spec/design/tasks, depth-reviewed); red → green: `coreDirFor`/`schemaDirFor`/`core.ts`/`fetch-core.sh` key on `database/design.yaml`; `make test-fast`, `cargo fmt`, `cargo clippy -D warnings`, `bun run check` green.
- core `ci/add-hosted-ci` → PR #6: OpenSpec `add-hosted-ci`; new `rust.yml` (lint + `test-fast`, first hosted Rust CI); `dbd_pins` inventory fix; `serde_json 1.0.157`; `rg` install; lane self-test detached-aware. `make test-fast`, 9 `check-*` gates, `cargo audit` green on GitHub.
- Core checkout fast-forwarded to `510799be` (`core-v0.29.1`); sensei repointed to `sensei-hq/sensei.git`, branch off `64c9257a`.

**Remaining (Batch 1):**
1. Merge core #6, then sensei #27 (waiting: sensei `windows` job).
2. Release sensei patch: `make bump v=patch` → PR develop→main → `make release` (checklist: CI green, CHANGELOG, docs/website sync, shipped-artifact verify).

**Next command:** `gh pr checks 27 && gh pr merge 27` (and core #6), then `make bump v=patch`.

**Open:** website PR #42; Batch 2 = install blockers (#2/#4/#6/#7/#8/#9/#11) each with own OpenSpec + depth review.

**Known broken:** nothing; unstaged leftovers `database/ dojo/ supabase/` in sensei worktree are untracked monorepo remnants (harmless post-fix; do not commit).

## Parallel slice — dōjō log ingestion (branch `fix/dojo-log-ingestion`)
**Done:** 5fe487fb red → 844aaae9 reuse a persona's session until its last minute (was a
refresh per dōjō call) → 6e0869b4 register only an offer the dōjō has not answered today (D5).
sensei `fix/federation-pull-hourly` (284b03bf): rules/artifacts pull 300 s → 3600 s. Daemon
signed out of cloud dōjō (logs → 0); 60k revoked auth.refresh_tokens deleted.
**Remains:** merge both PRs → `make release-core` → move sensei's pin → release → install.
**Note:** engine suite needs `SENSEI_FRONT_ENDS` (e.g. `../sensei-shell/app`);
`a_live_edit_reaches_the_queue…` is timing-flaky under the full serial run.
