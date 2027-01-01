# Checkpoint (current)

**Slice:** scenario-gap build-out (2026-12-31) — gap report + six scenario sets committed on develop (`e36f32b7`).

**Done:** gap report at `docs/analysis/scenario-gaps-report-2026-12-31.md`; 55 new scenarios — `scan-live-updates.feature` (ScanProgress 3-variant × 2-mode matrix), `cli-flows.feature` + module README (07-cli-commands was zero-scenario), `mentor-guidance.feature` (#85/#46), `indexer-pruning.feature` (#52), `guardrails.feature` (#53), `bind-and-round-trip.feature` (#49). Unbuilt behaviour marked `# gap: <issue>`; the one `# pinned:` scan-state test verified to resolve. Pre-commit fast tests green at commit.

**Remain (from report §6, in order):** CI gate on `# pinned:` names; app e2e ↔ scenario linkage; openspec canonical-spec decision; 57 vacuous `#[ignore]` pins; 242 unowned `NO TEST` scenarios; WizardState/ScreenShell/toggles component-state sets; Kotlin ingestion scenarios. Tracking issues filed 2026-12-31: core #81 (pin gate), #82 (vacuous pins), #83 (NO TEST ownership), #84 (openspec), #85 (Kotlin), #86 (toggles/health sets); sensei #143 (e2e linkage + ScanProgress pins), #144 (WizardState/ScreenShell sets).

**Next command:** implement the `# pinned:` CI gate (highest leverage per report §6.1), or user-directed: #86 items 3+6 decisions, then 1.0.0 scope call.

**Open questions:** 1.0.0 scope (which of #85/#46/#48/#49/#50/#52/#53 block a major); scaffold relocation (#86 item 3); CLI naming (#86 item 6).

**Known-broken:** nothing new. LICENSE holder rename (Sensei HQ → Sensei HQ LLC) committed in both repos: core `895657ee` (+ split template), sensei `bf7ab80ad` (landed on `main` — the checkout's branch at commit time; flag for owner).
