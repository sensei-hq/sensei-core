# Design — two-phase placement

## D1 — When a parse does not wait

`process_file` for a file whose adapter declares a compiler:

| task | current compile for its project | what happens |
|---|---|---|
| live, first pass | yes | placed with it (today) |
| live, first pass | no | symbols indexed, calls `placement_pending`, placement pass queued |
| placement pass (`awaits_compile`) | — | waits for the compile and places (today's path) |
| not live (scan) | — | waits for the compile and places (today's path) |

"Current" is `CompilerSessions::ready_for(engine, package_dir)`: a compile that has finished for the project the
package belongs to and still matches its sources. It never starts or waits for one.

**The wait is in the queue, not the parse.** `compiled_for` already never compiles or waits; what holds an edit is
`process_repo_files` enqueuing every file parse *blocked on* the project's `CompileProjects` task. A **live** fan-out
therefore enqueues its parses unblocked (the compile still runs, for the placement passes); a non-live fan-out keeps
the block. Live on 2026-11-30 the probe's parse sat blocked behind a `compile_projects` running past 6 minutes.

## D2 — The placement pass

`Task::for_file(ProcessFile, …).forced(true).live(task.live)` with `awaits_compile = true`, blocked on
`enqueue_covered(CompileProjects)`. Forced, because the first pass recorded the file's hash and an unforced pass
would skip it. `awaits_compile` rides `retry()` like `live`, so a retried placement pass still waits instead of
looping back to a provisional parse.

## D3 — What the provisional pass writes

The file's nodes (functions, types, their positions) exactly as the walk mints them; every call site an unresolved
edge with reason `placement_pending`. The file's `parsed_at` stays unset: `CompileProjects` compiles the packages of
unparsed files, and live on 2026-11-30 a provisional parse marked parsed left the compile with nothing to compile
(9 ms) and the placement pass with no compile, so the call ended `engine_not_run`. Unset, reads also keep the file
pending until the placement pass marks it. The placement pass replaces them through the normal per-file re-index, which
prunes the file's vanished nodes and replaces its out-edges.

## Assumptions

| assumption | status | basis |
|---|---|---|
| a new symbol is what an agent looks for first after an edit; its callers can wait for the compile | asked | user chose two-phase, 2026-11-30 |
| bulk scans must not parse twice | verified | cost: every file would be parsed again after each compile |
| nothing places a compiled-language call from syntax today | verified | `index.rs:406`: `compiled = None` makes every call `engine_not_run` |
| `edges.unresolved_reason` is free text | verified | `database/ddl/table/sensei/edges.ddl:15` |
| the edit's wait is the queue block, not `compiled_for` | verified | `compiled_for` returns the finished compile or `Err`, never waits (`compiler_session.rs:272`); `process_repo_files` blocks each `ProcessFile` on `CompileProjects` (`repo_scan.rs:298`) |
| the 180 s parse failures seen live are the compile wait | defaulted, then disproved | they were `relay.rs` and `types.ts` exceeding the parse budget on their own; a separate issue |
| a forced re-parse replaces the provisional rows | verified | a re-parse prunes the file's vanished nodes (`prune_file_nodes`) and replaces its out-edges (`delete_edges_from_sources`) before inserting (`process.rs:906`, `pipeline.rs:912`) |

## Interpretations

"Mark provisional placements" could mean placing calls from syntax and flagging them, or not placing them until the
compile. Chosen: not placing. A syntax guess, even flagged, is an answer the compiler may contradict, and the design
of #141 is that a compiled language's edges are the compiler's.

## Simpler alternative

Raising the parse budget past the compile time: parses would stop failing, but an edit would still take minutes to
appear. Rejected by the user's choice.
