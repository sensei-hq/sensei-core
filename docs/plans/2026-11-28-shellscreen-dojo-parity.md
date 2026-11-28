# #530 parity — dōjō screens off legacy `Screen` (D87 §9)

23 Scr screens + the 2 relay panes migrated, zero legacy `Screen` importers
left under `screens/` and `relay/`. Every existing spec and e2e is green
(2550 unit, 5 e2e), except the sanctioned hook retirements noted at the
bottom. `bun run check` clean.

View ids are `dojo.<area>.<screen>` — one per kind of view, never per org or
run — except the shared `dojo.workspaces` (one component, both areas) and
`dojo.placeholder`. Marks are kanji-only per contract §7; where the old
header had none, the mark is new (noted per screen). Shell search stays off
everywhere except Billing and Sharing, which already searched on the raw
shell. Counts become stats-band cards; header buttons become toolbar `add`
items with the same onclick/disabled (dead ones stay dead, as before);
tabs, notices and status rows move to the body top verbatim. Three bare
route wrappers stay on the legacy `Screen` deliberately — headerless scroll
containers with no header to migrate, and nesting shells would break the
panes' own (`(inbox)/+page`, the run page's empty/error branches,
`invites/accept/+page`).

## Per-screen moves

- `ScrInbox` — eyebrow/title/count/badge → shell (受); counts → stats
  ('In flight', 'Need you' when > 0); filter tabs stay atop the body; error
  notice and rows unchanged. [inbox specs]
- `ScrSharing` — raw ScreenShell → shared wrapper (same view
  `dojo.you.sharing`, same search); mark from its nav entry, as before.
  [shell/build specs]
- `ScrBilling` — raw ScreenShell → shared wrapper (same view
  `dojo.org.billing`, same search); bands now persist via view-states.
  [build/panels specs]
- `ScrHealth` — head → shell (観); body unchanged. [health specs]
- `ScrIdentity` — head → shell (鍵); body unchanged. [identity specs]
- `ScrIntegrations` — head → shell (繋); body unchanged. [integrations specs]
- `ScrMyMetrics` — head → shell (測); body unchanged. [metrics specs]
- `ScrApprovals` — head → shell (承); queue count → stats ('In queue' —
  retitled, the screen title is already 'Approvals'); rows unchanged.
  [consoles specs]
- `ScrConstitution` — head → shell (静); packs link → toolbar `add` (same
  onclick); rules unchanged. [constitution specs]
- `ScrContributions` — head → shell (共); tally badges → stats band; rows
  unchanged. [govern specs]
- `ScrTeams` — head → shell (組); team count → stats ('On roster' —
  retitled, the title is 'Teams'; hidden until the read lands); rows
  unchanged. [teams specs]
- `ScrKnowledge` — head → shell (蔵); prune-policy pill → body top
  verbatim; library unchanged. [knowledge specs]
- `ScrTriage` — head → shell (門); candidate count → stats; scopes button
  → toolbar (still handler-less); queue + detail pane unchanged. [consoles
  specs]
- `ScrScopes` — head → shell (規); new-scope button → toolbar (still
  handler-less); rows unchanged. [scopes specs]
- `ScrMyDojos` — head → shell (結); membership count → stats; sync →
  toolbar (same onclick/disabled); sync message → body top; groups, empty
  state and Azure unchanged. [govern specs]
- `ScrOrgHome` — head → shell (社 — new, the old header had none); the
  reactive 'N workspaces…' title kept; needs band + rows unchanged.
  [org-overview specs]
- `ScrOrgLadder` — head → shell (掟); new-rule → toolbar (same onclick);
  sections unchanged. [org-overview specs]
- `ScrRulePacks` — head → shell (束); browse button → toolbar (still
  handler-less); packs unchanged. [rule-pack specs]
- `ScrRoleSurfaces` — tab-reactive head → shell (規, all reactive as
  before); call-to-action → toolbar (same onclick); tabs + body unchanged.
  [role-surface specs]
- `ScrPlaceholder` — eyebrow/title → shell (築, from its own empty state);
  shared `dojo.placeholder`. [placeholder specs]
- `ScrWorkspaceDelivery` — workspace name → shell title (納); back link →
  body top; boards unchanged. [delivery specs]
- `ScrWorkspacePreview` — name/repo → shell (件); back link +
  delivery-link/status row → body top verbatim; preview unchanged. [relay
  specs]
- `ScrWorkspaces` — eyebrow/title/count → shell (場); count → stats
  ('Listed' — retitled, the title is 'Workspaces'); filter → toolbar
  (still handler-less); rows + empty/error states unchanged. [relay specs,
  e2e workspace-filing]
- `RelayList` — eyebrow/title/count → shell (受, `dojo.relay.inbox`);
  badge, notify toggle and filter tabs → body top verbatim
  (locale-rendered, untouched); cards unchanged. [relay specs]
- `RelayDetail` — session identity → shell (観, `dojo.relay.run`); back
  link, status badge, progress, notice and tabs → body top verbatim
  (locale-rendered, untouched). [relay specs]

## Store, provider, test bed

- `view-states.svelte.ts` gains `viewStatesStore()`, the
  `{ get, set, error }` adapter over the localStorage map; the root
  layout provides it once via `setViewStates`, so no screen decides
  persistence for itself.
- `vitest.config.ts` setupFiles gain `tests/stubs/match-media.ts` and
  `resize-observer.ts` (mirroring the app's; inert by design — the shell
  needs both at mount for the phone rule and the body-reachability shim).
- `packages/ui/ShellScreen.svelte`: the body probe moves last so the
  body's first child stays the screen's own content (the spacing specs
  pin this).

## Sanctioned spec edits

The migration retires three mechanisms, and the specs that pinned them
move with it — all other specs are unedited:

- `screen-shell.spec.ts`: the layout inventory accepts `ShellScreen`
  (screens and panes); the route-wrapper check documents the deliberate
  bare-`Screen` stays.
- `screen-panels.spec.ts` + new `ScreenPanels.harness.svelte`: the
  remembered-panels specs render billing/sharing through a harness
  wiring the real store (the screens no longer own persistence).
- `spacing.spec.ts`: `root()` reads the shell body first, legacy
  fallback for unmigrated screens.
- `consoles.spec.ts`, `org-overview.spec.ts`: the Triage/OrgHome rhythm
  specs query `[data-screen-body]` — the legacy body hook is gone with
  the move.
- `govern-dojos.spec.ts`: the sync-button spec queries
  `[data-screen-header]` (the button is still in the screen's own
  header, now the shell's toolbar); the 'In triage' stat and the row
  chip assert separately.
- `ScrBilling.build.spec.ts`, `ScrSharing.shell.spec.ts`: the
  import/render assertions move from raw `ScreenShell` to the shared
  `ShellScreen` from `@sensei/ui`.
- `view-states.spec.ts`: covers the new `viewStatesStore()` adapter.
