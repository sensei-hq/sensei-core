# Checkpoint — 2026-11-30 (code-read provenance complete, on develop)

**Slice:** OpenSpec `add-code-read-provenance` (index block on every code read).
**Branch:** `feat/worktree-overlay` in `lanes/index-fixes`; origin/develop at 9a438c258.

## Done
- Sections 1–6 (scope, pending set, envelope, read-your-writes, MCP NOTE, ship).
- Section 7: `path`/`branch` on the 5 code reads, `use_checkout` (pin/clear),
  `POST /api/code-scope`, reasons `no_checkout`, `branch_not_checked_out`,
  `branch_ambiguous`; every `fix` names the call parameters or the pin call.
- Installed and verified live through the MCP server (rokkit via `path`,
  branch miss NOTE, pin, per-call override, clear).
- Full suite green (5,330) after raising the dangling-reference ceiling to 1,194.

## Remaining
- Overlay phases 3–5, #548, #549, #550; release 0.28.3 (public/private flip).

## Next command
Start worktree overlay phase 3 (openspec change for the overlay walk).

## Open questions
- `scope.served` is a workspace UUID for a workspace scope (not a name).

## Known state
- Code reads were slow (4–44 s) during the post-restart re-index plus a
  `sensei.nodes` autovacuum; the slow statement is the existing callers query.
- develop carries Muse's DDL (run assistant column): the next install from
  develop needs that DDL applied by hand (same-version install).
