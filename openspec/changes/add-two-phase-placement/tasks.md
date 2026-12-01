# Tasks — two-phase placement

- [x] 1.1 `Reason::PlacementPending` (`placement_pending`): in `as_label`, `from_label`, `ALL`; casts doubt. Test:
      the label round-trips and the taxonomy counts it.
- [x] 1.2 `CompilerSessions::ready_for(engine, package_dir)`: a finished, current compile or `None`; never starts or
      waits for one. Test: `None` before a compile, the project after it, `None` once a source changes.
- [x] 1.3 `Task::awaits_compile`, carried by `retry()`. Test.
- [x] 1.4 `index_and_persist` labels every call `placement_pending` when told the placement is pending. Test: a
      pending file writes its nodes and only `placement_pending` call edges.
- [x] 1.5a `process_repo_files`: a live fan-out enqueues its `ProcessFile` tasks unblocked by the compile; a
      non-live one keeps the block. Test both.
- [x] 1.5 `process_file`: live + no ready compile → provisional pass + placement pass queued (forced,
      `awaits_compile`, blocked on the compile); a placement pass and a non-live parse wait as today. Tests for each
      row of D1.
- [x] 1.6 Verify live (2026-11-30, `lanes/index-fixes`, 1,637 tasks queued): a new function was parsed 29 s after
      the write (before: over 8 minutes) and `search` returned it with state `indexing`; its call was
      `placement_pending`. The placement half did NOT complete live: the placement pass ran 30 minutes later and found
      no compile, so the call ended `engine_not_run`. Cause, older than this change: the project's compile either
      exceeds the 1,800 s budget or is lost when the scan's compiler session resets ("not compiled by this scan");
      the lane has 118,927 `engine_not_run` call edges against 9,858 compiler-placed. Tracked separately.
- [x] 1.7 CHANGELOG. (No `docs/guide` exists in this repository; the change's design is the reference.)
