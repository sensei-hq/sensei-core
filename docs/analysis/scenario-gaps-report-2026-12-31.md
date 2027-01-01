# Scenario gaps report — where things break repeatedly

Date: 2026-12-31. Sources: the 51 `.feature` files / 1,045 scenarios under
`sensei-core/docs/prd/modules/`, git history and open issues in `sensei` and
`sensei-core`, and the scenario deep-review of the same day. Companion
scenario files authored with this report are listed in §5.

## 1. What exists, and where the holes are

The engine-side corpus is deep: 759 scenarios carry a `# pinned:` Rust test,
scenarios and tests have been co-evolved since module 01. The holes are
systematic, not random:

| Area | Scenario state | Consequence |
|---|---|---|
| CLI module (`01-foundation/07-cli-commands`) | **zero scenarios** | Every CLI surface (auth, models, builds, upgrade) is untested at flow level; #86 items 3+6 have nothing to pin against |
| Mentor/facets (#85 sensei, #46 core) | **zero scenarios** | The whole skill-facet → judgement → guidance loop is unspecified; unbuildable as a flow, hence unbuilt |
| Prune (#52), guardrails (#53), Kotlin ingestion | **zero scenarios** | Indexer scope and safety behaviour undefined; any behaviour is "correct" |
| Dojo bind loop (#49) | consoles + pack adoption defined, **bind/round-trip absent** | The one user-visible flow (bind → adopt-in → echo) has no spec |
| Code map (ex-Atlas) | 38 scenarios, 11 `NO TEST` | The Atlas replacement shipped with the weakest pinning in the corpus |
| App (sensei repo) | 81 e2e specs, **0 references to any scenario** | Half-baked e2e: screens are exercised, flows are not specified anywhere |
| Openspec canonical specs | sensei-core 2, sensei 0 | The "canonical" spec layer is empty; PRD `.feature` files are the de facto specs |
| Component/state behaviour | **no scenario type exists for it** | Stateful shared components carry contracts in doc-comments only — see §2 |

Two structural defects compound the holes:

- **No CI gate on `# pinned:` names.** A pin can rot silently (rename the
  test, the scenario still claims coverage). 57 `#[ignore]`d data-dependent
  tests further make "pinned" sometimes mean "skipped when data absent".
- **242 `NO TEST` scenarios** sit in the corpus unowned — written aspirations
  with no tracking to the issue that should land them.

## 2. The exemplar: the indexer live-update component

`ScanProgress` (`sensei/app/src/lib/components/indexer/`) is one shared
component, three variants (mini / band / full), one state — `ScanState`
(`sensei/packages/state/scan/scan-state.svelte.ts`, ~500 lines, 780-line
unit spec). It is mounted in five places: the global layout footer, the
workspace/observatory/settings sidebars, and the setup scan page.

Its contract is load-bearing and subtle, and lives **only in doc-comments**:

- **Two modes, one subscription.** `attach()` observes passively (footer):
  it never triggers scans and must never write `done` — `done` gates the
  wizard Continue button, and a footer tripping it would skip the owned run.
  `start()` owns a run (setup page) and reaches `done`/`error`.
- **Variant is static per mount point**; runtime change happens through the
  state's own visibility (`expanded`, run status), never the prop.
- **Fault separation (#120):** `streamFault` is held apart from
  `daemonReachable` because the REST poller can prove the daemon answers
  while no live frame arrives. Conflating them made a dead stream behind
  fresh data read as a finished scan. Fixed in `9ac96b762`.
- **Join-one-run concurrency:** the footer effect and the setup page attach
  simultaneously on boot; concurrent callers must join one in-flight run
  instead of double-subscribing or dropping the setup trigger (generation
  counter retires runs a `reset()` overtook). The "scan dedupe" part of the
  zero-console-errors fix (`0bea2e990`) was this bug surfacing again.
- **Lifecycle:** `reset()` once per wizard session clears the run but keeps
  `expanded`; `attach()` is idempotent from any mount effect.

The unit spec covers the class. Nothing covers the **matrix**: variant ×
mount point × mode × daemon health (reachable / stream-dead / unreachable) ×
lifecycle (navigate away mid-run, wizard reset, app restart). Every breakage
in this component's history (`b273ce0d6` introduction → #120 fault UI →
console-fix dedupe) was a cell of that matrix asserting itself in production
first. This is the recurring pattern the user named: **component/state
contracts without scenarios get re-broken by each new mount point.**

## 3. Other stateful components with the same hole

The scan component is not unique. Each of these carries a state contract in
code comments + unit tests, with no flow/state scenarios, and each has
broken at its integration seams before:

| Component / state | Contract at risk | Breakage seen |
|---|---|---|
| `wizard-state.svelte.ts` + setup loaders | Gated-module reads must not fire before their gate; phase order | "wizard skips gated-module reads (#549 follow-up)" existed because the contract was comment-only |
| ScreenShell (`@sensei/ui`) | Every screen's content must scroll inside the shell on every viewport | The Dec-2026 scroll audit: many screens blocked; fixed by shell-level CSS, regression via 46-route sweep — a component contract discovered by audit, not scenario |
| Release toggles (`foundation/toggles.rs`, engine gate) | Missing manifest → embedded v1 defaults; malformed → all-on | Shipped installs ran all-on because "no manifest" was never a specified state (#135) |
| Daemon `/health` + cache probe | Probe cost bounded; cache TTL vs freshness | #134: per-request subprocess probe made health slow; the caching contract was unspecified |
| Relay (crew lanes) | Register/claim/report lifecycle, gate merge | "unregister takes the crew row first" fix — ordering contract in code only |
| Dojo sync states | Bind/adopt/round-trip per workspace | #49 open; only the sync substrate has scenarios |
| Connection/daemon-port state | Port resolution, single-instance guard, restart | Assumed `AddrInUse` guard broke under SO_REUSEPORT reasoning (#137) |

And the console-error batch (five 404s + `effect_update_depth_exceeded`)
was the same shape at app level: resource-serve symmetry and effect-depth
contracts existed nowhere as scenarios; the app wedge was the discovery
mechanism.

## 4. Recurring-breakage map (evidence)

Themes from fix history, 2026-Q4, mapped to the missing scenario type:

1. **Shared-component state contracts** — scan dedupe, stream-fault
   conflation (#120), ScreenShell scroll. Missing: component/state
   scenarios. → §5 file A.
2. **Absent-state behaviour** (missing manifest, missing daemon, dead
   stream) — toggles all-on (#135), health probe cost (#134), scan fault
   UI. Missing: system-flow scenarios for the degraded paths. → §5 files
   B (CLI auth/status degraded paths), E (guardrails).
3. **Flow seams between repos** — core #75/#76 fixes landed in core, broke
   or silently no-opped in sensei until consumed; embedded-toggle fallback
   needed both sides. Missing: cross-repo flow scenarios (bind loop §5F is
   the first).
4. **Unbuilt-feature ambiguity** — mentor (#85/#46), prune (#52),
   guardrails (#53): no scenarios, so "done" cannot be tested, only
   argued. → §5 files C, D, E define done.
5. **E2E without scenario linkage** — 81 app specs exercise screens, cite
   zero scenarios; regressions are found by audits (scroll, console) rather
   than by the suite. Fix direction: new component/state scenarios (§5A)
   must land **with** their Tauri-Playwright pins in the sensei suite, and
   each pin comment must cite the scenario file.

Process note (adopted 2026-12-31): new input arriving mid-work is queued,
analyzed, and crucial matters surfaced **before** any implementation switch.
Context-switching mid-implementation produces half-resolutions that are
never picked up again; the queue is worked in order at slice boundaries.

## 5. Scenario sets authored with this report

All under `sensei-core/docs/prd/modules/`, following the existing
convention (`# pinned:` = landed Rust/app test; `# gap: <issue>` = specified,
unbuilt — the gap marker is the tracking mechanism the 242 `NO TEST`
scenarios lacked).

- **A. `03-delivery/16-workspace-window/scenarios/scan-live-updates.feature`**
  — the ScanProgress three-variant × two-mode state matrix (§2), incl.
  fault separation, join-one-run, reset/expanded, navigate-away-mid-run.
- **B. `01-foundation/07-cli-commands/scenarios/cli-flows.feature`** — user
  flows: auth status/renew (degraded paths), models pull/list, builds
  status/reclaim, upgrade check, doctor; scaffold marked `# gap:` pending
  the #86 item-3 decision.
- **C. `02-insight/09-memory-and-knowledge/scenarios/mentor-guidance.feature`**
  — facet → capture-ready → judgement profile → one-concrete-fix guidance →
  feedback loop; no-profile and elicitation-declined fallbacks (#85/#46).
- **D. `01-foundation/04-code-graph/scenarios/indexer-pruning.feature`** —
  include/exclude paths, ignore-file respect, linked-worktree roots,
  cascade-safe scan-state prune (#52).
- **E. `01-foundation/01-bootstrap-provisioning/scenarios/guardrails.feature`**
  — disk-low refusal, memory-pressure pause/resume, doctor surfacing (#53).
- **F. `04-team/02-dojo-consoles/scenarios/bind-and-round-trip.feature`** —
  bind prompt → adopt-in → round-trip echo → unbind (#49).

## 6. Remaining queue (not authored here, in priority order)

1. **CI gate on `# pinned:` names** — a script/test asserting every pin
   resolves to a real test in either repo; converts scenario rot into a
   red build. Highest leverage per hour.
2. **App e2e ↔ scenario linkage** — backfill citations in the 81 specs;
   new specs (starting with §5A's pins) cite scenario files from day one.
3. **OpenSpec canonical specs** — promote §5 sets (and the 51-file corpus)
   into `openspec/specs/` or formally retire the empty layer; an empty
   canonical layer that looks authoritative is worse than none.
4. **57 vacuous `#[ignore]` pins** — replace data-dependent skips with
   fixture-seeded tests or downgrade the pin to `# gap:` honestly.
5. **242 `NO TEST` scenarios** — assign each an owning issue or delete;
   an aspiration with no owner reads as coverage.
6. **Component/state scenario template** — §5A is the first of its kind;
   WizardState, ScreenShell, and toggles (§3) should each get the same
   treatment next, in that order.
7. **Kotlin ingestion scenarios** — zero today; needed before any Kotlin
   parser work is scheduled.

## 7. Definition-of-done changes adopted

- A shared component's state contract is **not done** until its
  variant × mode × health × lifecycle matrix exists as scenarios and the
  cells that can run headlessly are pinned.
- Every new app e2e spec cites the scenario file it pins.
- `# gap:` replaces bare `NO TEST`: a gap names the issue that closes it.
- "Pinned" requires the named test to execute in CI, not merely exist.
