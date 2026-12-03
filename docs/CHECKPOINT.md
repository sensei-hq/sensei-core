# CHECKPOINT — develop (2026-12-02): step 9 done; #588 slice 1 landed

**Architecture step 9 done; ready for the repo split** (this session). Tests:
engine 2,165 · store 809 · indexer 989 · senseid (shell) 692.
- Crates: `model`, `indexer`, `transcript`, `relay`, `store` (every query),
  `engine` (domain + workers + gateway_setup + layer guard). `senseid` = the
  shell: `api`, `main.rs`, `store_tests`, `shell_tests`. Shell-test fixtures
  sit behind each crate's `test-support`.
- Local core CI: `make ci-core`, `ci-placement-floor`, `ci-dojo-db`,
  `dojo-deploy-prod CONFIRM=dojo-prod`; `make test-affected` before a push.
- Decisions (user): store + workers are core; `database/` (DDL) is public.
- Dangling ratchet 1,145; module cycles 1 (`tasks`/`watcher`).
- Next: repo step 4 (rename `sensei` → `sensei-core`) and 5 (public
  `sensei`: shell + app + database + release, core as a tagged git dep via
  a read-only deploy key) — awaiting the user's approval.

**#588 slice 1 LANDED** (other session) — uncompiled files reach the ladder
unstamped (`place_with` None arm). Floor parser arm 47.28% ≥ 45% ratchet;
engine arm unchanged. Next: slice 2 (mint lib· edges from imports).
Open: ts-driver floor cells red-on-develop (untyped JS) — needs a
type-it/exclude-it/ratchet-it decision, not silent.

Follow-ups: two Kotlin grammars share `tree_sitter_kotlin` (backlog);
`enrich_community_descriptions` masks a read error; `unregister_root`
discards a restart error; `churn::run_git` → `git::run_text`; #589 relay
crew order/close (other agent).
Lessons: a git inside a git hook wipes the index (use `git::command`); a
probe inside `crates/` changes the corpus the ratchet measures — probe
from outside; `git mv` stages renames.

Known-broken: none. Repo `sensei-hq/sensei` is PRIVATE; CI billing blocked.
