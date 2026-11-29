# Checkpoint — 2026-11-28 (dojo linter added, pushed)

**Slice:** dojo ESLint adoption (new, off #530 head).
**Branch:** `chore/dojo-linter` (pushed ef5630bc6).

## Done
- `dojo/eslint.config.js` (js/ts/svelte recommended, non-type-aware)
  + `bun run lint`; first run 921 → 0 (generated dirs ignored,
  `_` convention + no-base-path documented, 17 files fixed).
- Green: lint 0, check 0, 2550 unit.

## Remaining
- Merge #530 to develop (+ PR), then this branch, then close #428.
- Needs user go-ahead for the merges.

## Next command
Merge review, then merge fix/530-dojo-shellscreen to develop.

## Open questions
- None.
