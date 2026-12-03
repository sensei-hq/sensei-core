# CHECKPOINT — develop (2026-12-03): repo split in progress; #588 slice 1 landed

**Repo split in progress** (this session). develop = `c60ee7a9d`.
- Done: step 9; private `sensei-core` (renamed); empty private `sensei`;
  `sensei-foundation` (core names nothing public); `database/` + `logger` core.
- Done: split manifest + gate (`make check-split`: every file one owner, every
  cross-repo read follows depends_on); frontends read the core via
  `packages/testing/core.ts` (`.core/` at the pinned tag, `scripts/fetch-core.sh`).
- Decided (user): four repos — core, sensei (public), dōjō (private), relay
  (private, a PAID ADD-ON to sensei + dōjō; nothing names it). Relay slices all
  land here first; then one coordinated cut; nothing public before relay leaves.
- Relay spec `docs/spec/relay/2026-12-03-relay-as-its-own-repo.md` (S1–S9).
  S1 DONE: `make check-relay-ratchet` (rust 370, ts 138, db 48 → 0).
- Next: S2 host renames (RelayRunStatus → model RunStatus, SegmentState →
  StepState, host module id for runs/playbook/planner).
- Filed #590 (tests read seed jsonl). Open: Q5, Q10 in the relay spec.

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
