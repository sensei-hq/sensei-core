# Tasks — two-phase placement

- [ ] 1.1 `Reason::PlacementPending` (`placement_pending`): in `as_label`, `from_label`, `ALL`; casts doubt. Test:
      the label round-trips and the taxonomy counts it.
- [ ] 1.2 `CompilerSessions::ready_for(engine, package_dir)`: a finished, current compile or `None`; never starts or
      waits for one. Test: `None` before a compile, the project after it, `None` once a source changes.
- [ ] 1.3 `Task::awaits_compile`, carried by `retry()`. Test.
- [ ] 1.4 `index_and_persist` labels every call `placement_pending` when told the placement is pending. Test: a
      pending file writes its nodes and only `placement_pending` call edges.
- [ ] 1.5a `process_repo_files`: a live fan-out enqueues its `ProcessFile` tasks unblocked by the compile; a
      non-live one keeps the block. Test both.
- [ ] 1.5 `process_file`: live + no ready compile → provisional pass + placement pass queued (forced,
      `awaits_compile`, blocked on the compile); a placement pass and a non-live parse wait as today. Tests for each
      row of D1.
- [ ] 1.6 Verify live: write a new function in a lane under load; `search` finds it within seconds and says
      `indexing`; after the compile its calls are placed.
- [ ] 1.7 CHANGELOG; `docs/guide` indexing page.
