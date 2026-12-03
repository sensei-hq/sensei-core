# CHECKPOINT — develop (2026-12-03): relay extraction S4a landed; #588 slice 1 landed

**Repo split in progress** (this session). develop = `96880a0ac`.
- Done: step 9; private `sensei-core`; empty private `sensei`; `sensei-foundation`
  (core names nothing public); `database/` + `logger` core; split manifest + gate
  (`make check-split`); frontends read the core via `packages/testing/core.ts`.
- Decided (user): four repos, one-way relay → dōjō → sensei (public) → core. Relay
  is a PAID ADD-ON; nothing names it. All relay slices land here, then ONE cut
  into `~/Developer/sensei-hq/relay` (its `docs/` is the user's — leave out).
- Relay spec `docs/spec/relay/2026-12-03-relay-as-its-own-repo.md` (S1–S9).
  DONE: S1 ratchet; S2 host renames + toggle modules (`runs-planning`, `relay`);
  S3 `published.*` views (host read contract); S4a `sensei-relay-store` crate.
  Ratchet rust 330 / ts 138 / db 50; transition core→relay 3, sensei→relay 4.
- Next: S4b — red arch guard "engine names no relay crew worker", then move
  `engine/src/relay_events.rs` + `tasks/relay_{health,janitor,lease_sweep}.rs`
  into `crates/relay-engine` (`sensei-relay-engine`); update senseid callers
  (`server.rs` spawns, `handlers/relay.rs`, `store_tests/relay_gate_tests.rs`).
  Then S5 seams E1–E8, S6 relayd, S7 db project, S8 dōjō seams, S9 the cut.
- Open: Q5, Q10 in the relay spec. Filed #590.

**#588 slice 1 LANDED** (other session). Next: slice 2 (mint lib· edges from
imports). Open: ts-driver floor cells red-on-develop (untyped JS) — decision.

Follow-ups: two Kotlin grammars share `tree_sitter_kotlin`;
`enrich_community_descriptions` masks a read error; `unregister_root`
discards a restart error; `churn::run_git` → `git::run_text`; #589 (other agent).
Lessons: never pipe `git commit` in an `&&` chain; `commit -- paths` runs the
hook against a temp index that disagrees with the worktree — commit from the
full index; a git inside a git hook wipes the index.

Known-broken: none. `sensei` repo private + empty until the cut; core CI is local.
