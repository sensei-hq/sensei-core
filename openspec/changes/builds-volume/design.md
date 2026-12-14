# Design: builds-volume

Moved from sensei#61 into core #30 (2026-12-14). Slice 1
(read-only discovery + reclaim dry-run report) is active;
phases 2-5 below remain the plan.

## Current state (measured 2026-12-13)

- `/Volumes/Builds` is an APFS volume in container `disk3` (140G);
  all 13 discovered Rust workspaces under `~/Developer` are linked
  (`link-build-dir --check` clean). Folder names derive from the
  full workspace path, so worktrees cannot collide.
- `link-build-dir`: move `target/` to the volume (old volume copy
  set aside as `.stale-<ts>`), symlink, `.git/info/exclude`,
  `tmutil addexclusion`. A plain in-repo `cargo clean` deletes the
  symlink — the failure this feature must make impossible to hit
  silently (daemon notices unlink and re-offers/re-does the link).
- `reclaim-space`: dry-run default; cargo section finds
  `CACHEDIR.TAG` dirs, skips git-tracked and recently-built
  (keep-days=2), cleans via dummy-manifest
  `cargo clean --target-dir` (link-preserving). Docker/brew/
  Playwright sections exist. Live result on adoption day: ~18G
  reclaimed on the volume, stale `.stale-*` copies (33G) ageing out
  under keep-days.
- JS footprint here is small (Bun: app `node_modules` 420M) — the
  near-term churn problem is Rust-first, which the phases reflect.

## Feature shape (for the implementation batch)

- **Daemon-owned registry** of workspace → volume folder, derived
  from disk (symlink target + CACHEDIR.TAG), never a second
  hand-maintained list. Status is read-only first: doctor/report
  output, no mutation, so adoption is safe to ship early.
- **Linking** reuses the script semantics exactly (move, set-aside,
  symlink, excludes). Moves are the risky step: consent model for a
  17G cross-volume move is an implementation-batch decision (prompt
  once per workspace vs link-new-workspaces-only and leave existing
  unlinked ones reported).
- **Reclaim** runs as scheduled housekeeping beside the existing
  terminal-barrier cleanups, fail-open, with the same keep-days
  policy and reporting. The shell script stays as the manual verb;
  the daemon must not fight it (same CACHEDIR.TAG discovery).

## Depth review — open questions the implementation batch must settle

1. **Move cost**: Builds and the boot volume share APFS container
   `disk3`; is the 17G relink a metadata-cheap same-container rename
   or a byte copy? Measure before promising "instant link" in UX.
2. **Spotlight**: is the Builds volume indexed? If yes, churn still
   reaches mdworker (just not `~/Developer` watchers) — consider
   `mdutil` exclusion as part of link setup.
3. **Symlink-hostile tools, per ecosystem**: proven for cargo.
   `node_modules` (pnpm hardlinks), `.venv` (interpreter path
   baked into shims — relocating breaks it; link only before first
   install), JVM `target` and .NET `bin/obj` (generally tolerant).
   Each needs a spike + a kill-test before being offered.
4. **Consent + failure**: unlink detection after a stray
   `cargo clean` — daemon re-links silently or asks? A failed move
   midway must leave a working `target/` (set-aside-first ordering
   already guarantees this; keep it).
5. **Multi-user machine**: this host has 8 users; the volume folder
   naming is per-path, not per-user. Ownership/permissions model
   for shared volumes needs a decision before any daemon writes.
6. **Linux/Windows**: no APFS. Linux = second mount/partition or
   `$XDG_CACHE_HOME`-style redirect where the toolchain allows;
   Windows = junction on a second drive. Rides sensei #15; do not
   design Windows/Linux in the macOS batch beyond naming the seams.
7. **Parallel worktrees**: per-worktree folders exist by naming;
   the open part is lifecycle — who creates transient folders for
   agent runs and what reclaims them when the worktree merges.
   Reclaim keep-days partially answers it; a run-scoped TTL may be
   needed.

## Phases (implementation batch order)

0. Done (scripts, local only).
1. Read-only status in senseid (doctor/health): linked state, sizes,
   stale copies, reclaim dry-run report.
2. Link-on-register for new workspaces + unlink detection and
   repair offer.
3. Scheduled reclaim in the daemon (cargo section first).
4. Per-ecosystem opt-in linking, spike-gated per ecosystem.
5. Worktree/transient build folders with lifecycle reclaim.

Each phase ships behind the same gates as other senseid work; phase
1 alone is shippable without the rest.
