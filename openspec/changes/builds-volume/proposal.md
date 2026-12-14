# Proposal: builds-volume — a senseid feature (core #30)

Moved from sensei#61 (user direction 2026-12-14, core-first).
Original plan authored in sensei-hq/sensei
`openspec/changes/builds-volume/`; this copy is the core home.

## Why

Rust build churn on the main volume floods filesystem-event
watchers with events no indexer should act on, and build caches
from many workspaces pile onto one volume with no owner. Locally
this is already solved by hand: an isolated APFS volume
(`/Volumes/Builds`) holds every workspace's `target/` behind a
symlink (`link-build-dir`), and `reclaim-space` reclaims stale
caches. The scripts work; they are not a feature — the daemon
neither knows about the volume nor helps maintain it.

## What Changes (this slice)

Phase 1 only — read-only status in core:

1. **Discovery**: volume folders and workspace link state
   derived from disk (symlink targets + `CACHEDIR.TAG`), with
   sizes — semantics mirroring `link-build-dir --check`.
2. **Reclaim dry-run report**: idle cargo caches and stale
   copies beyond keep-days, mirroring `reclaim-space`'s cargo
   section. Reporting only; nothing is deleted.

Surfacing in `senseid doctor`/health lands with the sensei
follow-up once the core report exists. Linking, scheduled
reclaim, ecosystems, and parallel worktrees stay later phases
(design.md), each behind its own spec tasks.
