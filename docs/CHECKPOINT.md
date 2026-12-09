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
