# An edit is searchable before its project recompiles

## Why

A file in a compiled language (Rust today) is placed against its whole project's compile. Any edit changes the
project's source fingerprint, so the next parse waits for a full recompile, and at most two compiles run at once on
the machine. Live on 2026-11-30 a new file in `lanes/index-fixes` was scheduled at once by the live band (#584) and
still had no parse outcome after 8 minutes: its `compile_projects` ran past 6 minutes, and three parses waiting on
it failed at their 180 s budget. A search for the function just written answers "not found" for minutes, which
breaks the "Edit then query" scenario of `add-code-read-provenance`.

## What Changes

- A **live** parse (an edit, `Task::live`) of a compiled-language file does not wait when its project has no current
  compile. It indexes the file's symbols now and labels every call in it `placement_pending`, and queues a placement
  pass: the same file, forced, blocked on a fresh compile. When the compile lands the placement pass re-parses the
  file with it, as today.
- A bulk parse (a scan, not live) still waits for the compile: parsing every file twice would double indexing cost.
- `placement_pending` is a new unresolved-call reason, distinct from `engine_not_run` (the compiler failed): it says
  the placement is coming, not that it is missing.
- Nothing is placed from syntax for a compiled language, provisionally or otherwise: the compiler-graded guarantee
  (#141) holds for every edge that is placed.
- While the placement pass is queued the file stays in the read's `pending` set, so a read says `indexing` and
  returns the new symbols.

## Impact

- Code: `indexer/facts.rs` (reason), `indexer/compiler_session.rs` (a non-blocking accessor),
  `tasks/handlers/process.rs` (the two passes), `tasks/mod.rs` (`awaits_compile` on a task).
- No DDL: `edges.unresolved_reason` is text.
- Spec: `code-index` gains "Edits land before their compile".
