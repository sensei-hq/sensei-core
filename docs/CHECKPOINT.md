# CHECKPOINT — develop 0898596fc (2026-12-01)

**Index freshness (index-fixes lane):**
- Queue bands: live edits > indexing > everything else (#584 decided, built).
- Two-phase placement (`openspec/changes/add-two-phase-placement`): an edit's
  symbols are searchable at once (live: 29 s, was 8+ min); calls stay
  `placement_pending` until the compile. Compile slots now taken in the queue,
  not inside the 1,800 s budget; #586 open for incremental compiles.
- karpathy-guidelines rule pack (library, opt-in) + design assumptions ledger
  + plan-depth check 7 + scope-discipline reviewer.
- Overlay: 3.1 `active_branches`, 3.2 `core` kind + `core_folder_id`, scan
  refactor (`walk_and_record` / `enqueue_index_chain`).
- Lanes cleaned: WP8 (#445) + About phase B merged; 30 branches retired.

**Toggles (#549) landed 2026-11-30** — follow-ups: redeem form UI;
release-key provisioning (CI secret + SENSEI_RELEASE_PUBKEY); CI down on billing.

## Remaining
- Install + confirm compiles finish (was 64 abandoned in 3 days).
- Overlay 3.3: BuildCore (git archive → core folder → index chain), then 3.4–5.
- Decide: adopt karpathy-guidelines by default (measure first).
- Not filed: big files (relay.rs, types.ts) exceed the 180 s parse budget;
  branch_switch swallows a lookup error (scan.rs:720). #548, #550, release 0.28.3.

## Next command
`psql -d sensei -c "SELECT status, count(*), max(duration_ms) FROM activity.task_executions WHERE task_kind='compile_projects' AND started_at > now() - interval '2 hours' GROUP BY 1"`

## Known state
- Live DB hand-synced to develop's DDL (`dbd diff --scope default` = 0).
- 4 Keychain tests fail only in unattended full runs ("needs approval").
