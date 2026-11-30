# Checkpoint — 2026-11-29 (code-read provenance, merging to develop)

**Slice:** OpenSpec `add-code-read-provenance` (index block on every code read).
**Branch:** `feat/worktree-overlay` in `lanes/index-fixes`, develop merged in.

## Done
- Sections 1–6 (scope, pending set, envelope, read-your-writes, MCP NOTE,
  ship). Full suite green after 2 fixes (watcher flake; ratchet 1,193).
- Installed; live: unregistered worktree → labelled main rows + NOTE;
  `wait_ms` → `waited_ms`; re-index → `indexing` + `absent_is_unproven`.
- #582 filed (folders.status reads indexed while files await a parse).

- Merged-tree full suite green (5,324); origin/develop fast-forwarded to e55a08f1a.

## Remaining
- Overlay phases 3–5, #548, #549, #550; release 0.28.3 (public/private flip).

## Next command
Start worktree overlay phase 3 (openspec change for the overlay walk).

## Known state
- Lane has 1,748 files with no parse outcome (#582 class); reads say `indexing`.
- Code reads are slow (4–44 s) while the post-restart re-index and a
  `sensei.nodes` autovacuum run; the slow statement is the existing callers query.
- develop now carries Muse's DDL (run assistant column): the next install
  from develop needs that DDL applied by hand (same-version install).
