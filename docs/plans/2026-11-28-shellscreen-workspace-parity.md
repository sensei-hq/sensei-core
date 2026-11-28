# #528 parity — workspace pages off legacy `Screen` (D87 §9)

13 files migrated, zero legacy `Screen` importers left under `(workspace)/`.
Every existing spec and e2e is unedited and green (4112 unit tests), except the
one sanctioned allowlist retirement noted at the bottom. `bun run check` clean.

Marks come from the workspace rail's own section entries
(`workspace-sidebar-view.ts` kanji + `KANJI_ICONS`, #133-safe); where the old
header had no mark, the rail's entry is new (noted per screen). View ids are
`workspace.<section>` — one per kind of view, never per workspace id. Shell
search stays off everywhere (bespoke search UIs stay in their bodies).

## Per-screen moves

- `about/` — workspace name/goal → shell title/description; mark new from the
  rail (情). Form incl. binding flow unchanged. [binding/load/metadata specs]
- `overview/` — workspace mark/name/eyebrow (+ repo chip folded into context)
  → shell; FTR readout → one stats card (hidden until the read lands, so the
  error state shows no counts); hero and sections unchanged. [decide/view
  specs]
- `memories/` — title → shell title; mark new from the rail (憶); hero, lists
  and detail unchanged. [page, state, chip, load specs]
- `patterns/` — title → shell title; mark new from the rail (型); followed /
  anti-pattern rows unchanged. [page.spec]
- `libraries/` — title → shell title; mark new from the rail (蔵); counts row
  (total/wrapped/local/conflicts hook) → body top verbatim — NOT stats,
  because e2e pins `library-conflicts-count`; filter toggle + search + rows
  unchanged. [page/load specs]
- `impact/` — title/description → shell; mark new from the rail (響); counts
  and rows (already in the body) unchanged. [page + state specs]
- `instruments/` — title → shell title; mark new from the rail (器);
  tools/calls/errors readout → stats band (hidden on read error); services
  unchanged. [page/load/state/bubbles specs]
- `traceability/` — title → shell title; mark new from the rail (跡); counts
  → stats band (hidden on read error); scan button → toolbar `add` (same
  onclick/disabled, hook kept via attrs — the e2e clicks it); rows unchanged.
  [page/load specs, e2e workspace-window-flows]
- `delivery/` — header mark/title/eyebrow/description → shell; boards
  unchanged. [suite]
- `integrations/` — header mark/title/eyebrow/description → shell; forms
  unchanged. [suite]
- `tickets/` — header mark/title/eyebrow/description → shell (reactive board
  title kept); boards unchanged. [screen/page/state specs]
- `metrics/` — count-or-Metrics title → shell title (same expression, so its
  h1 still reads "N signals"); the `metrics-header` hook rides the shell root
  so specs and e2e keep finding the h1 through it; grid unchanged.
  [page/load/state/settings/chart/drilldown specs, e2e
  workspace-window-metrics]
- `metrics/[key]/` — selected signal names the shell (fallback "Metric");
  back link + breadcrumb trail stay at body top with hooks intact (e2e pins
  the 3-segment trail); rail, chart, drilldown and actions unchanged.
  [detail-state, load specs]

## Sanctioned inventory edit (one)

`error-surfaces.spec.ts`: dropped the workspace-traceability allowlist entry
(`text-danger` "N broken" count) — the count now renders through the shell's
own stat tone, so the hand-coloured use is gone by construction, which is what
the stale-entry guard exists to report.
