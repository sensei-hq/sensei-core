# CHECKPOINT — 2026-12-07: dōjō sync drained the Supabase disk-IO budget — fixed

**Slice:** Supabase `sensei-hq` was "running out of Disk IO Budget". Cause: the local
daemon's `dojo_sync` ran every 60 s (a local `sensei.schedules` edit from 2026-08-28; the
seed is 3600 and the `modified_at` guard kept the edit) and re-sent the graph tail
(unplaced slice + manifest) every cycle. `dojo.file_graph_slices` replaces the unplaced
nodes wholesale, so that was ~2,750 `graph_nodes` deletes + inserts a minute.
Deployments were not the cause (all dbd statements together: ~3k blocks).

**Done:**
- Local `dojo_sync` interval set to 3600. Re-measured: zero cloud writes and zero
  token refreshes after the change.
- core `develop` (pushed, ff36411f): 79c83bc0 red tests → bedb7f17 skip the tail when
  its digest (`sync_state.remote_version`) is unchanged and no file batch went;
  graph-sync.md step 5 updated. ff36411f: `test-affected` no longer runs `senseid`.

**Remains (not started):**
- Ship it: `make release-core v=…`, then move sensei's core pin and release. The
  installed daemon has the 3600 interval but not the skip yet.
- Token refresh on every use (`live_session`): one `auth.refresh_tokens` row per call.
- No-op upserts: `file_repository_workspace` `do update` lacks an `is distinct from`
  guard; `register_repository` is called for every repo on every cycle.
- Decide whether a local schedule edit may override a shipped default forever.

**Next command:** `make release-core v=0.29.1` (when shipping).

**Open:** the archive checkout `~/Developer/sensei-hq/sensei` had `core.bare=true` and a
stale working tree (develop moved by another worktree). Fixed by hand; cause unknown.

**Known broken:** none.
