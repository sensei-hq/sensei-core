# CHECKPOINT — develop (2026-12-03): relay S5 E1–E3 landed; #588 slice 2 landed

**Repo split in progress** (relay session).
- Decided (user): four repos, one-way relay → dōjō → sensei (public) → core. Relay
  is a PAID ADD-ON; nothing names it. All relay slices land here, then ONE cut
  into `~/Developer/sensei-hq/relay` (its `docs/` is the user's — leave out).
- Relay spec `docs/spec/relay/2026-12-03-relay-as-its-own-repo.md` (S1–S9).
  DONE: S1 ratchet; S2 renames + toggle modules; S3 `published.*` views; S4
  `sensei-relay-store` + `sensei-relay-engine`; S5 E1 registry
  (`~/.sensei/services/*.json`, foundation), E2 MCP lists/forwards service
  tools, E3 `GET /api/addons` + app rail "Add-ons" + `/addons/[name]` frame,
  E6 `/hook/gate` asks deciders first (strictest wins, silent = fail open),
  E7 run nudges merge providers' (dōjō read failure now 500/502, not `[]`),
  E8 host side (every seam checks the module). develop = `056d47da1`.
  Ratchet rust 326 / ts 138 / db 50; transition core→relay 2, sensei→relay 6.
- Next: E5 generic event feed (SSE of StateEvents); add-on schedules via the
  registry (host stops naming relay_health/janitor/lease). Then S6 relayd
  (moves the relay gate classifier, dōjō nudges, crew API, UI); S7; S8; S9.
- Open: Q5, Q10 in the relay spec. Filed #590.

**#588 slice 2 LANDED** (other session) — member-of-imported-type rung mints
lib· from imports; parser ratchet 47% (measured 49.16%). Next: slice 3
(receiver closures). Open: ts-driver floor cells (decision); #591.
The ownership test red from relay S4a (`impl RelayStoreExt for PgStore`) is
FIXED: a trait impl on another package's type mints no owner (indexer R4).

Lessons: never pipe `git commit` in an `&&` chain; commit from the full index
(`commit -- paths` runs the hook on a temp index); a git inside a git hook
wipes the index.

Known-broken: none known. `sensei` repo private + empty until the cut.
