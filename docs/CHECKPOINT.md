# CHECKPOINT — develop (2026-12-03): repo split in progress; #588 slice 1 landed

**Repo split in progress** (this session). develop = `cd74a5e5b`.
- Done: step 9 (crates model/indexer/transcript/relay/store/engine; `senseid`
  = API + entry point); rename to private `sensei-hq/sensei-core`; empty
  private `sensei-hq/sensei` (pavan-katakam: maintain).
- Done: `sensei-foundation` (config, paths, schema + deploy, toggles, engines)
  out of bootstrap; `database/` and `logger` are core. Guard:
  `architecture::the_core_names_nothing_public`. Full suite green.
- Decided (user): dōjō → its own private repo; `packages/` + theme public with
  the app. User asked to extract relay to its own private repo too — scoping.
- Next: relay scope → dōjō repo → public `sensei` tree (core as tagged git
  dep, deploy key) → make public → run its CI (user approved).
- Filed #590: tests read seed jsonl instead of the seeded tables.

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

Known-broken: none. `sensei` repo private + empty until the split lands; core CI is local.
