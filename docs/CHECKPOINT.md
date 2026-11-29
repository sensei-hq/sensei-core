# Checkpoint — 2026-11-29 (code-read provenance, installing)

**Slice:** OpenSpec `add-code-read-provenance` (index block on every code read).
**Branch:** `feat/worktree-overlay` in `lanes/index-fixes` (head a42eac6dd).

## Done
- Sections 1–5 (scope, pending set, envelope, read-your-writes, MCP NOTE) + docs.
- Full suite: 5309 pass; 2 reds fixed (watcher test flake under load;
  dangling-ref ratchet 1,188 → 1,193). fmt + clippy clean.
- #582 filed (folders.status reads indexed while files await a parse).

## Remaining
- 6.2 live: edit a worktree file + query at once → fresh row + waited_ms;
  query an unregistered worktree → labelled main rows + NOTE.
- Tick 6.2/6.3, push, merge to develop.
- Later: overlay phases 3–5, #548, #549, #550.

## Next command
`make crates && make install-service` (CARGO_TARGET_DIR unset), then `/mcp` reconnect.

## Open questions
- None. No DDL in this slice.
