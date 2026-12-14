# Checkpoint (current)

**Slice (resume):** skill-capability design committed; coursework training app built outside the repos; evaluator redesign parked pending expanded user requirements.

**Done:** sensei-core `b98d5a9a` — `docs/spec/skill-capability/` (F01–F17, evidence-quoted scoring + coverage badges, gap→guidance, B1–B6, sync, pilot runbook). sensei app `2b9d99594` — surfacing design. Both NOT pushed. In the restructure folder (not a git repo): `docs/05` band experiment (Band D settled: D1 Principal Architect, D2 Technology Leader org-wide); `coursework/` + `coursework-app/` (Astro) — 61 courses, diversified visuals, diagnostic-first flow, deep clarify→solve→break→revise freeform scenarios, combined Sensei+questionnaire scoring; `coursework/ANALYSIS.md` + `coursework/RESEARCH.md` (F01–F18 training corpus, 30 sources). Verified: builds, serving, data/scoring simulations. NOT verified: browser playthrough (headless Chrome hung, terminated).

**Remaining:** user expanding requirements for deeper evaluator/interaction design; then rebuild training material from RESEARCH.md. Sensei B1–B6 unchanged (facet-pass writer first). Optional: push commits, give restructure a git home, emaki film renders, browser QA pass.

**Next command:** `npm run dev` inside the restructure folder's `coursework-app/` — walk Diagnose → My path → course → Reassess in a real browser.

**Open:** evaluator surfacing model (parked by user); pilot vocabulary freeze + retention window (B6); long-term home for coursework.

**Known broken:** nothing verified broken. Known limits: keyword scoring is gameable, rubric is self-marked, fact-matching is heuristic. Known gap: `session_facets` unwritten (B1 addresses).

**Retained context:** Batch 1 shipped v0.29.1 (sensei PRs #27/#28, core #6; closed sensei #12/#13/#2, core #3). Batch 2 install blockers remain (#7/#8/#9/#4/#11/#6; 2 OpenSpecs planned). Parallel slice: dōjō log ingestion core PR #8 + sensei PR #30 in flight (session reuse `844aaae9`, D5 register-only-changed `6e0869b4`, rules pull 300s→3600s `284b03bf`; daemon signed out of cloud dōjō). Engine suite needs `SENSEI_FRONT_ENDS`; one timing-flaky test noted there.
