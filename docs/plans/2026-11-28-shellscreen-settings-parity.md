# #529 parity — settings pages off legacy `Screen` (D87 §9)

11 files migrated, zero legacy `Screen` importers left under `(preferences)/`.
Every existing spec is unedited and green (4112 unit tests); `bun run check`
clean. No spec file needed structural edits this slice.

View ids are `settings.<section>`. Every page keeps its hooks, empty states
and error states; shell search stays off (the one bespoke search keeps its
binding in the filters band).

## Per-screen moves

- `general/` — header mark/title/eyebrow → shell; preference form (incl.
  switches) unchanged. [general specs]
- `assistants/` — header → shell; install cards + detect flow unchanged.
  [page.spec]
- `dojo/` — header + description → shell; identity cards, travels, pending
  unchanged. [page/connection/state specs]
- `extensions/` — header → shell; catalog rows, toggles and notices unchanged.
  [suite]
- `inference/` — header → shell; assignment + local-model panels unchanged.
  [suite]
- `instruments/` — header → shell; section unchanged. [suite]
- `libraries/` — header → shell; section unchanged. [suite]
- `metrics/` — header + description → shell; matrix unchanged. [state spec]
- `providers/` — header → shell; section unchanged. [suite]
- `roots/` — header → shell; roots section + load-error line unchanged.
  [suite]
- `workspaces/` — header → shell; search input → filters band snippet (same
  `workspaces.query` binding, `settings-workspaces-header` hook kept); list
  unchanged. [suite]
