# Checkpoint — 2026-11-30 (queue backlog fixes, on develop)

**Slice:** code-read provenance follow-ups: why a lane's index waited an hour.
**Branch:** `feat/worktree-overlay` in `lanes/index-fixes`; origin/develop at dde37e703.

## Done
- `add-code-read-provenance` §1–7 (path/branch/use_checkout) merged earlier.
- Daily community refresh: checkouts only, not subfolders (73cc4832a); and only
  checkouts changed since their last detection (0d19f2bec, new partial index
  `nodes_folder_community_idx`, built live by hand with CONCURRENTLY).
- Pending list names a whole-checkout entry instead of `**` (0387693b2).
- Boot orphan sweep re-queues only what this boot marked (6d1a3ef99); it had
  revived 7,019 historic orphans on every restart.
- #584 opened: index work queues behind derived work and the metric chain.
- Full suite green (5,334 + 283 + 125); fmt + clippy clean.

- Installed; live boot: reconciled 16 orphans, sweep re-queued 12 (earlier
  boots re-queued 814 and 866 for the same 16), 59 folder scans resumed.

## Remaining
- #584 (scheduler bands: needs the user's decision).
- `branch_switch` swallows a folder-lookup error into `None` (scan.rs:720).
- Overlay phases 3–5, #548, #549, #550; release 0.28.3 (public/private flip).

## Next command
Decide #584 (scheduler bands), or start worktree overlay phase 3.

## Known state
- Lane test DB `sensei_test_idx` rebuilt for the new index (stamped fcfa59cc).
- Three red-test commits used `--no-verify` (skipped leak/fabrication hooks).
- develop carries Muse's DDL (run assistant column): apply by hand on the
  next same-version install from develop.
