# CHECKPOINT — develop 2cfa792c8 (2026-12-01)

**Per-lane test-template DBs LANDED** — `make test-template` and
the Rust suite default to `sensei_test_<lane>`; shared
`sensei_test` keeps serving explicit URLs, CI and old lanes.
Lane removed. Suite + clippy + fabrication green at landing.

**#569 learnings epic landed** (9034826b2); **toggles (#549)**
landed 11-30 (follow-ups: redeem UI, release-key provisioning,
CI down on billing).

Develop background: index freshness (two-phase placement),
karpathy-guidelines default-on, overlay 3.1–3.2, relay refactor
lanes active. Main checkout is bare; land via temp worktrees.

Next: next roadmap slice per audit.
Open questions: none.

Known-broken: none. test-db env-blocked (Docker down).
