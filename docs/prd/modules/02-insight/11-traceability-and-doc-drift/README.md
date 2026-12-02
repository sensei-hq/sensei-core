# Traceability & Doc Drift · M11

**Plane:** insight · **Status:** [roadmap/02-insight.md](../../../../roadmap/02-insight.md) ·
**Serves:** solo developer ([persona 1](../../../03-personas.md#1--solo-developer--the-wedge)),
team developer ([persona 2](../../../03-personas.md#2--team-developer--the-inheritor))

## Purpose

Traceability answers *"do the docs still match the code?"* When a README says
`` `LoginService.authenticate()` `` and the codebase has since renamed it to
`authenticateWithCredentials`, the doc is lying. The drift scanner reads
backtick-wrapped identifier mentions in doc nodes and cross-references them against
the live code graph, emitting **drift items** with a confidence split: high (the code
identifier is gone; auto-fixable on an unambiguous rename), medium (it exists but the
signature changed), low (possible false positive, review-batch). The same machinery
produces bidirectional doc↔code links and doc-doctor lint findings (stale docs,
undocumented public, ambiguous references). The user feels this module as *sensei
catches the doc lie before the next reader does* — "Doc drift: 3".

> **Status honesty.** The deletion-of-symbol scanner is real and careful — but as of
> 2026-08-05 `traces_to` = 0 rows, `covers` is file-stem proximity (not
> identifier-level), drift is doc-**file** level (0 `section` nodes), and
> `expected/actual_signature` are NULL everywhere. Requirement-level traceability
> depends on the M4 code-graph fixes (`section` nodes, deterministic ids).
>
> **Also (2026-10-14):** `sensei.trace_links` and `sensei.doc_lint_findings` are **not
> in the DDL**, and `get_trace_links` is **not a registered MCP tool** — both are
> designed, not built. `drift_items` lives in the **`inference`** schema with a 3-value
> `drift_status` (`current | drifted | broken`), not a confidence tier.

## In scope / out of scope

- In: `scan_project_doc_drift` (triggered on doc change, code change, or daily full
  refresh); identifier extraction + signature comparison; drift-item lifecycle
  (`open → fixed → resolved_auto`, dismiss); an **apply-fix endpoint** that is
  designed, not built — no `/api/traceability/**` route exists, and
  `GET /api/graph/doc-drift` is the only drift route (`routes.rs:332`); branch-scoped
  drift lists; bidirectional `trace_links`; doc-doctor lint findings + enforcement
  modes (audit-only / warn / block); auto-generated doc stubs.
- Out: `section`-node granularity of the code graph (M4 — the prerequisite for
  requirement-level traceability); library-upgrade drift surfacing (M12 — reuses the
  scanner); the code graph itself (M4); narration-cache copy (M7-owned pipeline).

## Surfaces

- **API** — `GET /api/graph/doc-drift` (`codebase::doc_drift`, `routes.rs:332`) is
  the whole surface today; `POST /api/traceability/{id}/apply-fix` is specified and
  not built; Workspace Overview `Doc drift`
  stat; Observatory + Workspace Traceability screens. The expansion drawer's
  `get_trace_links(node)` tool **does not exist** (gap `G-TRACE-TOOL`).
- **Daemon** — `db/pg_store/graph.rs::scan_project_doc_drift` (+
  `api/handlers/workspace_detail.rs`), `analysis/doc_drift.rs`
  (identifier extraction — unit-tested, no DB round-trip).
- **App** — Traceability screens (list, filter by confidence/state, Expected-vs-Actual
  drawer); Insights violation cards for high-confidence drift; /sensei:validate
  optional gate.

## Data invariants

- `inference.drift_items` (note: the **`inference`** schema, not `sensei`) — one row per
  broken reference: `folder_id` + `doc_node_id` + `code_node_id` (nullable);
  `expected_signature` / `actual_signature`; **`status`** (`drift_status`:
  `current | drifted | broken`); `detail`; `detected_at` / `resolved_at`. There is **no**
  `doc_path` / `line_number` / `mentioned_identifier` / `confidence` / `suggestion`
  column — the confidence-tier + `open|dismissed|fixed|resolved_auto` state machine
  described here is **designed, not built**.
- **Idempotent scan.** Same doc scanned twice produces the same rows.
- **Branch-scoped.** Drift items record against the active branch (M3 branch
  versioning); a branch switch flips the list.
- **Self-healing.** A row whose identifier resolves back to a live node transitions
  to `fixed` at the next scan without user action; rows persist briefly so Impact can
  credit the fix.
- **Auto-fix bar is strict.** Auto-fix only for high-confidence unambiguous renames:
  `follow_count ≥ N` AND `name_similarity ≥ 0.85`.
- `sensei.trace_links` — **does not exist in the DDL** (designed). Bidirectional
  doc↔code links are unbuilt → gap `G-TRACE-STORE`.
- `sensei.doc_lint_findings` — **does not exist in the DDL** (designed) → gap
  `G-TRACE-STORE`.
- **Stopwords.** `` `TODO` ``/`` `TBD` `` must never become drift items.

## Signals shown

| Element | Meaning | Worked example | Decision it drives / next step |
|---|---|---|---|
| Workspace Overview `Doc drift` stat | `count(*) … where state='open' and project_id=X` | "Doc drift: 3" | open Traceability and fix the drifted docs |
| High-confidence drift | identifier gone (or unambiguous rename) | README: `authenticate()` → `authenticateWithCredentials` | apply the fix (`apply-fix`) |
| Medium-confidence drift | identifier exists, signature changed | Expected-vs-Actual drawer | update the doc's signature from the Expected-vs-Actual drawer |
| `get_trace_links(node)` *(not built)* | both directions around a node | "3 docs reference `RefreshTokenStore`" | not built — today, open the referencing docs by hand before changing the node |
| Doc-doctor findings | stale / undocumented / inconsistent / broken | severity-filtered on the Traceability screen | fix by severity: refresh stale docs, document undocumented exports |

## Done gate

- `scan_project_doc_drift` returns `{broken_added, resolved, docs_scanned}` and the
  counts stay stable across ticks when nothing changed.
- A README rename `foo()` → `bar()` produces a high-confidence drift within one tick
  of either doc or code update; with clear git-log evidence + auto-fix enabled, the
  doc is rewritten; otherwise it surfaces as a suggested-fix card.
- The Workspace Overview stat equals the Traceability screen's open-count for the same
  workspace — the aggregate and the list never diverge.
- Branch switch flips the drift list; a resolved row advances to `resolved_auto` on
  the next scan; `expected` and `actual` are never both NULL on a rendered card.
- False positives stay out: `` `TODO` ``-class words never drift.

```bash
psql -A -t -c "select status, count(*)
                 from inference.drift_items
                 where folder_id in (select id from sensei.folders where name='sensei')
                 group by status" -d sensei
```

## Wrong gate

- **Stat shows 3, list shows 5** — aggregate and list queries diverged.
- **Auto-fix rewrites a doc on weak git-log evidence** — threshold too loose.
- **Drift items persist after the identifier reappears** — resolve pass not running.
- **Branch switch leaves the previous branch's drift** — filter regressed.
- **Same identifier drifts in every doc that mentions it** — dedup across docs
  missing when the underlying change is uniform.
- **`expected`/`actual` both NULL on a "broken" card** — useless card.
- **Force-of-habit: section-level traceability claimed before M4 ships `section`
  nodes** — must read as partial (doc-file level) until the graph provides it.

## Scenarios

- [`scenarios/traceability.feature`](scenarios/traceability.feature) — scan triggers,
  confidence tiers, apply-fix, links, lint.

## Open gaps

- Requirement-level (`section`-node) traceability is gated on the M4 code-graph fixes
  — see [02-insight.md](../../../../roadmap/02-insight.md) and the indexer capability
  roadmap (`history/analysis/2026-08-05-indexer-capability-coverage.md`). No
  dedicated register row beyond that.
- **`G-TRACE-STORE`** — `sensei.trace_links` / `sensei.doc_lint_findings` have no DDL;
  bidirectional links and doc-doctor findings cannot persist.
- **`G-TRACE-TOOL`** — `get_trace_links` is not a registered MCP tool.

## Related

- [spec/pipeline/traceability](../../../../spec/pipeline/traceability.md) — the
  scanner, bidirectional links, doc-doctor, enforcement modes (legacy depth, folds
  here; carries the roadmap/partial banner).
- [spec/pipeline/capture](../../../../spec/pipeline/capture.md) — branch versioning;
  [spec/pipeline/analyzer](../../../../spec/pipeline/analyzer.md) — scan scheduling.
- [spec/pipeline/library-intelligence](../../../../spec/pipeline/library-intelligence.md) —
  library-upgrade drift reuse.
- [history/analysis/2026-08-05-indexer-capability-coverage](../../../../history/analysis/2026-08-05-indexer-capability-coverage.md).
- [features/03-observatory.md](../../../../features/03-observatory.md) — Traceability
  section status.
- [prd/02-objectives.md](../../../02-objectives.md) · [prd/01-vision.md §The core loop](../../../01-vision.md#the-core-loop).
- Crate: `crates/senseid/src/db/pg_store/graph.rs` (`scan_project_doc_drift`),
  `crates/sensei-model/src/model/analysis/doc_drift.rs`.