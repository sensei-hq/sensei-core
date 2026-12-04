# Relay as a paid add-on, in its own repo (spec, 2026-12-03)

Status: **design, not built.** No code changes yet.

## Product framing (user, 2026-12-03)

> "lets think of relay as an add on app to sensei, dojo. it can rely on existing local sensei db and dojo, and adds
> functionality on top as an add on / plugin. this way we can have sensei as a free product, relay as a paid add on
> and dojo covering the enterprise/teams aspects."

The rules that follow from it:

| Rule | Meaning |
|---|---|
| Two hosts | **sensei** (the local daemon, its DB, app, MCP and CLI) and **dōjō** (the teams web app, moving to its own private repo). |
| Relay depends on both | It may read sensei's local DB and call dōjō. |
| Nothing depends on relay | No code, schema or config in sensei, sensei-core or dōjō names relay. |
| Hosts work alone | sensei without relay is the full free product. dōjō without relay is the full teams product. |
| One-way repos | Earlier decision (2026-12-02): dojo → sensei → sensei-core. No two repos may depend on each other. |

Builds on `docs/plan/2026-12-01-private-core-public-shell.md`, the guards in `crates/engine/src/architecture.rs` and
the toggle and entitlement spec `docs/spec/2026-11-29-release-toggles-vouchers.md`.

Counts were taken in this worktree on 2026-12-03 with `rg --no-ignore -g '!target' -g '!node_modules'`, `find` and
`wc -l`. "Prod" means the lines before a file's first `#[cfg(test)]`.

---

## 1. Verified inventory

Two groups carry the relay name. They share no code and no tables:
- **Crew lanes**: the local Relay screen.
- **Phone line**: the dōjō mirror of runs, gates and replies.

§2 sorts every piece into a bucket.

### 1.1 Sizes

| Piece | Files / lines |
|---|---|
| `crates/relay` (`sensei-relay`) | 6 src + Cargo; 4,723 lines (2,600 prod) |
| `crates/store/src/pg_store/relay/*` + `relay_janitor.rs` | 14 files; 17,490 lines (9,350 prod) |
| Engine, crew lanes: `relay_events.rs`, `tasks/relay_{health,janitor,lease_sweep}.rs` | 4 files; 1,114 lines (797 prod) |
| Engine, phone line: `relay_drivers/*` (1,042), `dojo/relay_*` (975) | 9 files; 2,017 lines |
| Engine, phone line, non-relay names: `tasks/handlers/publish_run.rs` (593), `publish_segments.rs` (124); `dojo/client.rs` relay methods (`:338-540`) | — |
| `crates/senseid/src/api/handlers/relay.rs` | 7,826 lines (2,218 prod); `store_tests/relay_gate_tests.rs` 77 |
| `senseid` phone line | `sessions.rs` `put_to_phone` (`:450-500`), `hook_gate` (`:574`); `runs.rs` nudges (`:464-510`) |
| `crates/dojo-protocol/src/relay.rs` | 808 lines |
| MCP | 28 `relay_*` tools in `crates/mcp/src/lib.rs` (dispatch `:698`, `:841`, `:1165-1190`), `main.rs:241,371,600`; tests 3 files, 396 |
| CLI | `sensei relay`: `crates/cli/src/main.rs:115-116,373,1716-1761` |
| DDL, `relay` / `relay_archive` | 37 files, 1,153 lines (11 enums, 11 tables, 8 views; 7 archive tables); 26 policies; 2 apply; 17 SQL tests (3,364 lines) |
| DDL, `dojo.relay_*` | 8 files, 208 lines (`ddl/{table,enum,function}/dojo/relay_*`); 3 policies; 3 SQL tests |
| App | `app/src/**/relay*`: 96 files, 10,585 lines; `app/e2e`: 14 files, 2,432 lines |
| `packages/state/relay/` | 32 files, 8,348 lines |
| dōjō | `dojo/src/**/relay*`: 63 files (case-sensitive) / 67 files, 8,228 lines (case-insensitive) |
| Plugin hooks | `marketplace/plugins/sensei/hooks/{gate.ts,gate.test.ts}`; `sensei-muse/hooks/gate.sh`; `sensei/hooks/session-start:138-149` |

### 1.2 Crew lanes: outbound edges (what it uses)

| Edge | Site |
|---|---|
| `sensei-model` (`agent_spawn`, `paths`, `secret_scan`, `catalogue`) and `sensei-foundation` (`util::which_binary`) | `crates/relay/src/gate.rs:17,137,243,347`, `host.rs:7`, `lib.rs:354` |
| Core tables: `sensei.tracker_tasks/trackers/tracker_task_keys` | `pg_store/relay/backlog.rs:120-124,155` |
| Core tables: `sensei.workspaces` | `rows.rs:364` |
| Core tables: `sensei.folders/repositories` | `relay_janitor.rs:13-14` |
| Catalogue words | `relay/mod.rs:1188` → `assistant_catalogue.rs:31-34` |
| `impl PgStore` + `self.pool()` | `relay/mod.rs:18`, `pg_store/mod.rs:764` |
| `ticker::run_scheduled` (`sensei.schedules`) | `relay_lease_sweep.rs:183`, `relay_janitor.rs:279`, `relay_health.rs:180` |
| `notifications` | `relay_health.rs:137,162` |
| `StateEvent` | `relay_events.rs:10` |
| `AppState` and the SSE framework | `handlers/relay.rs:58,1899-1914` |
| `launch_repo_path` / `relay_catalogue` | `handlers/relay.rs:2003-2008` |
| UI: `@sensei/ui` | 13 files |
| UI: `@sensei/state` base | `packages/state/relay/client.ts:4-5` |
| UI: app-local modules (glyphs, opener, storage keys, port) | e.g. `app/src/lib/relay/QueueRow.svelte:8`, `lane-view-store.ts:5` |
| UI: daemon HTTP `/relay/*` and SSE `/api/relay/events` | `packages/state/relay/client.ts:76-106` |

### 1.3 Inbound edges (hosts naming relay)

**Rust and Cargo.** 36 files outside the relay-named files match the relay identifiers. The regex covered both groups
(`sensei_relay`, `pg_store::relay`, `relay(_archive).x`, `/api/relay`, `/relay/`, `relay_{lease,janitor,health,events}`,
`StateEvent::relay_*`, `LaneChange`/`RunChange`, `dojo_protocol::relay`, `relay_drivers`, `dojo::relay_*`,
`PublishRelaySegments`, `SENSEI_RELAY_GATE_TOOLS`). Comments are included; the S1 guard strips comments and tests,
so S1 sets the exact ceiling. The main sites:

| Site | Edge |
|---|---|
| `store/Cargo.toml:16`, `engine/Cargo.toml:27`, `senseid/Cargo.toml:19` | depend on `sensei-relay` |
| `store/src/pg_store/mod.rs:16,610-611`; `runs.rs:212-215` | relay modules; `RelayRunStatus` |
| `store/src/pg_store/assistant_catalogue.rs:121-200` | `relay_catalogue`; reads `relay.crews` (`:198`) |
| `model/src/runs.rs:16` | `RelayRunStatus` is the local run's status |
| `model/src/model/events.rs:186-450` | relay event constructors |
| `model/src/model/task/schedule.rs:39-41` | relay schedule names |
| `model/src/model/dojo/gate.rs` | phone-gate types plus the hard-block classifier |
| `engine/src/plan_graph.rs:18` | `SegmentState`, `RelaySegment` |
| `run_watchdog.rs:35`, `tasks/watchdog_scheduler.rs:37` | `RelayRunStatus` |
| `tasks/advance_run_scheduler.rs:54-59,97,113` | enqueues `PublishRun` |
| `tasks/handlers/advance_run.rs:45` | `relay_drivers::driver_for` |
| `tasks/mod.rs:46-48,221,750`, `executor.rs:194-196` | task kinds |
| `engine/src/toggles.rs:343-346` | `/api/relay/`, `/api/runs`, `/api/playbook`, `/api/planner` → module `relay-runs-autonomy` |
| `senseid/src/api/routes.rs:35,100-144` | 44 relay routes |
| `routes.rs:540-544` | `/hook/gate` |
| `server.rs:665-679` | spawns the relay workers |
| `stream.rs:241,253` | `StreamKind::Relay` |
| `sessions.rs:450-500,574-760` | hook gate and phone publish |
| `runs.rs:24,464-510` | run status and nudges |
| `scheduled_tasks.rs:66-74` | relay schedule rows |
| `mcp/src/lib.rs`, `main.rs`; `cli/src/main.rs` | relay tools; `sensei relay` |

**TypeScript.**

| Site | Edge |
|---|---|
| `app/src/routes/(observatory)/observatory-nav.ts:96-97`, `workspace/[id]/workspace-sidebar-view.ts:23` | nav entries |
| `app/src/lib/preview/dev.ts:3`, `storage-keys.ts:41` | dev preview, storage key |
| `packages/state/index.ts:15-150` | re-exports relay |
| dōjō: `routes/(app)/you/(inbox)/+layout.svelte:2-12`, `+layout.ts:2`, `you/(inbox)/runs/[run_id]/+page.{svelte,ts}` | the `/you` inbox is built from relay components |
| dōjō: `lib/components/screens/ScrInbox.svelte:7` | inbox filter |
| dōjō: `lib/server/workspaces-data.ts:246` | attach run to workspace |
| dōjō: `lib/server/admin-data.ts:244-265` | admin health rollup |
| dōjō: `routes/v1/t/[origin]/[org]/health/+server.ts:1-3` | health strip |
| dōjō: `service-worker.ts:54,71` | Web Push fallback |

**Database and distribution.**

| Site | Edge |
|---|---|
| `database/design.yaml:118-134` | relay in the dōjō scope |
| `design.yaml:212,220` | relay apply hooks |
| `import/staging/schedules.jsonl:18-20` | relay schedule rows |
| `ddl/procedure/staging/import_finding_classes.ddl:16` | staging seed writes `relay.finding_classes` |
| `apply/after/realtime_publication.sql:41-49` | `dojo.relay_*` in the realtime publication |
| `ddl/function/dojo/peer_run_status.ddl:13,24-25`, `tenant_live_session_count.ddl:24-25` | dōjō functions read `dojo.relay_sessions` |
| `ddl/table/activity/runs.ddl:53-54` | `dojo_session_id` |
| `marketplace/README.md:385` | `relayGate` |

### 1.4 Database coupling

| Check | Result | Evidence |
|---|---|---|
| FK `relay` → other schema | none | all 16 FKs in `ddl/table/relay` target `relay.*` (e.g. `tasks.ddl:38-42`) |
| FK other → `relay` | none | 0 hits outside relay |
| Soft refs | `workspace_id` plain uuid | `relay/crews.ddl:10`, `items.ddl:9`, `runs.ddl:17`, `tasks.ddl:16` |
| Views leaving relay | none | 8 views, `search_path to relay, extensions` |
| Cross-schema writer | one staging proc | `import_finding_classes.ddl:16` |
| RLS (`relay`) | 17 SELECT policies on the JWT `sub` | e.g. `policies/relay/crews.sql:7-9` |
| Grants (`relay`) | `apply/after/relay_api_grants.sql` | uses the shared roles (`apply/before/roles.sql:35-40`) |
| `relay` in Supabase | listed in the dōjō scope ("one schema, both planes") but unused | `design.yaml:118-134`. Supabase exposes only `public, graphql_public, dojo` (`supabase/config.toml:17`). The planned sync is `packages/state/relay/sources/realtime.ts:1-6` (#421/#427) |
| `dojo.relay_*` FKs | → `dojo.memberships`, `dojo.workspaces` | `relay_sessions.ddl:5,21`; `relay_inbox.ddl:8-10` |
| `dojo.relay_*` RLS | through `dojo.owns_membership` | e.g. `policies/dojo/relay_inbox.sql:30-34` |
| `dojo.relay_*` types | `dojo.segment_state`, `dojo.gate_severity` (not relay-named) | `relay_segments.ddl:11,16` |
| Run tables | `activity.runs.workspace_id references sensei.workspaces` | `ddl/table/activity/runs.ddl:5` |

---

## 2. Classification

Each piece goes in one bucket:
- **(a)** relay add-on: it moves to the relay repo.
- **(b)** host capability: it stays in sensei or dōjō, renamed if it carries the relay name, and becomes an extension point.
- **(c)** unclear: listed with a recommendation.

The test: would a free sensei user, or a dōjō team, with no relay need it?

### (a) Relay add-on: 16 pieces

| # | Piece | Why it is relay | Evidence |
|---|---|---|---|
| a1 | `sensei-relay` crate | Crew state machine, gate and envelope; only relay code uses it | `store/Cargo.toml:16`, `engine/Cargo.toml:27`, `senseid/Cargo.toml:19` are its only dependants |
| a2 | Crew store (`pg_store/relay/*`, `relay_janitor.rs`) | Reads and writes only `relay.*`, apart from five core reads | §1.2 |
| a3 | Crew workers (`relay_events`, lease sweep, janitor, health) | Serve crews only | `server.rs:665-679` |
| a4 | Crew HTTP API: 44 routes + SSE | Crew-only | `routes.rs:100-144`; `handlers/relay.rs` |
| a5 | 28 MCP `relay_*` tools | Crew-only | `mcp/src/lib.rs:698-1190` |
| a6 | `sensei relay` CLI | Crew status | `cli/src/main.rs:1716-1761` |
| a7 | `relay` / `relay_archive` schema (82 files) + finding-classes seed + `relay_catalogue`/`launch_repo_path` | Crew data; `launch_repo_path` reads `relay.crews` | `assistant_catalogue.rs:121-200` |
| a8 | App relay screens, `packages/state/relay`, relay e2e | Crew UI; no non-relay app file imports them | §1.3 |
| a9 | Phone projections `dojo/relay_{project,run_project,constitution,nudge}.rs` | Map runs, todos and rules onto the phone wire. They do nothing without a dōjō: `publish_relay_segments` returns 0 with no membership | `publish_segments.rs:28,103,112` |
| a10 | Phone publishers: `publish_run`, `publish_relay_segments` task kinds | Push to the dōjō phone line | `tasks/mod.rs:221,750`; `executor.rs:194-196`; `advance_run_scheduler.rs:54-59` |
| a11 | `DojoClient` relay methods | Call the dōjō `/relay/*` Worker | `engine/src/dojo/client.rs:338-540` |
| a12 | Hook gate's phone leg (`put_to_phone`, raise and await) + `model::dojo::gate` reply and decision types | Remote approval. Without a dōjō it already allows ("no dōjō enrolled") | `sessions.rs:450-500,717-738`; `gate.rs:39-160` |
| a13 | Run nudges from the dōjō inbox | Phone steering | `runs.rs:464-510`; `relay_nudge.rs` |
| a14 | Phone wire types: `RelaySessionUpdate`, `RelaySegment`, `RelayInbox*`, `RelayConstitution*`, `RelayReply`, acks | Relay's own dōjō protocol | `dojo-protocol/src/relay.rs:148-472` |
| a15 | `dojo.relay_*` tables, enums, `relay_inbox_bump_seq`, policies, tests, realtime entries, `peer_run_status`; `activity.runs.dojo_session_id` | Phone-line data. The mirror id becomes a relay-owned mapping table | §1.4; `runs.ddl:53-54`; `peer_run_status.ddl:13` |
| a16 | dōjō relay pages and Worker routes (`/v1/t/{origin}/{org}/relay/*`, `lib/relay*`, `console/relay` redirects); plugin gate hooks and session-start text | Phone UI and API; plugin wiring | §1.1; `marketplace/README.md:385` |

### (b) Host capability: 9 pieces

| # | Piece | Host | Why it stays | Rename / extension |
|---|---|---|---|---|
| b1 | Run records: `activity.runs/run_events`, store `runs.rs`, `/api/runs`, MCP `start_run`/`pause_run`/`register_plan`/`report_run_outcome`/`update_task_status`, `run_watchdog` | sensei | The plan and execute skills record runs locally; a free user needs them | `RelayRunStatus` → `sensei_model::runs::RunStatus` (`runs.rs:16`, `pg_store/mod.rs:16`, `run_watchdog.rs:35`) |
| b2 | `SegmentState` / plan-step state | sensei | `plan_graph.rs:18` is the core plan graph | Move it to `sensei-model` as `StepState`; relay maps it to its wire type |
| b3 | Hook ingestion `/hook/event`, TodoWrite capture | sensei | Capture is the free product | `/hook/gate` becomes a generic pre-tool decision point (E5) |
| b4 | Scheduler (`ticker`, `sensei.schedules`), notifications, SSE stream, `StateEvent` | sensei | Shared plumbing | Drop the relay constructors and schedule names (`events.rs:186-450`, `schedule.rs:39-41`, `schedules.jsonl:18-20`) |
| b5 | Assistant catalogue, `agent_spawn` | sensei | Setup and capture use them | `agent_spawn.rs:1` doc header only |
| b6 | Toggles, entitlement, vouchers, plan catalogue | both | The spec makes module access a function of plan, toggles and vouchers ("Billing controls") | Module `relay-runs-autonomy` also gates `/api/runs`, `/api/playbook` and `/api/planner` (`toggles.rs:343-346`); those get a host module id |
| b7 | Playbook and planner | sensei | Not relay functionality; only the module id ties them to relay | Under the renamed module (b6) |
| b8 | dōjō `/you` inbox shell | dōjō | Teams need an inbox without relay | Inbox extension point (X2); today it is built from relay components (`you/(inbox)/+layout.svelte:2-12`) |
| b9 | Wiring and generic plumbing the add-on plugs into | both | — | §3 |

### (c) Unclear: 5 pieces, with recommendations

| # | Piece | Question | Recommendation |
|---|---|---|---|
| c1 | Run **drive**: `relay_drivers` (claude `-p`, ACP observe) and the drive branch of `advance_run`; off unless `SENSEI_RUN_DRIVE` | Is autonomous driving free or paid? (`relay_drivers/mod.rs:47-52`; `advance_run.rs:10-16`) | **(a)**: autonomy is the paid value. Free sensei keeps run records (b1) |
| c2 | Hard-block + semantic classifier (`gate.rs:174-796`), which uses the gateway (`sessions.rs:619-643`) | Today its only effect is raising a phone gate | **(a)** with the gate. Make it (b) only if the free tier should block dangerous tool calls locally |
| c3 | dōjō Web Push (`relay-push*`, `dojo.push_subscriptions`, `notification_prefs`) | Only relay uses it today (`policies/dojo/push_subscriptions.sql:1-5`) | **(b)**: a dōjō notification channel, renamed. Relay sends through it |
| c4 | dōjō admin live-session health (`admin-data.ts:244-265`, `health/+server.ts:1-3`, `tenant_live_session_count`) | It counts relay sessions | **(a)** as a contributed admin tile (X5). Without relay the strip omits it |
| c5 | `workspaces-data.ts:246` (attach a run's session to a workspace) | Writes `relay_sessions` from host code | **(a)** behind an add-on hook on workspace binding |

**Totals:** 16 (a), 9 (b), 5 (c). With the recommendations applied: 19 (a), 10 (b).

---

## 3. Extension points

Each host exposes generic seams. The add-on fills them by data. No host code names relay.

### sensei (core and shell)

| # | Extension point | Generic form | Without relay |
|---|---|---|---|
| E1 | Service registry | `sensei-foundation::ServiceManifest` (name, base URL, UI path, nav title and glyph, module id, capabilities). Files in `~/.sensei/services/*.json`, written by the add-on's installer or on start | No services listed |
| E2 | MCP tool forwarding | `sensei-mcp` lists each registered service's `GET /mcp/tools` and forwards calls with a per-tool timeout (for the long hold of `relay_wait_for_task`, `main.rs:371,600`). Tool names stay `relay_*` | Tools absent |
| E3 | App nav and UI mount | Nav entries come from the registry. The add-on serves its own UI, opened in a Tauri window | No Relay nav entry |
| E4 | Read contract over the local DB | Published, relay-agnostic views (the `export` schema already exists, `ddl/view/export/*`) for tickets, workspaces, checkouts and catalogue words. A core test pins their columns | — |
| E5 | Event feed | A generic SSE of `StateEvent`s (run changed, session todo updated, hook event), so an add-on publishes runs without core task kinds (replaces a10's enqueue at `advance_run_scheduler.rs:54-59`) | — |
| E6 | Pre-tool decision | `/hook/gate` asks every service declaring `pre_tool_decision`, with a timeout, and fails open | Allow. Same as today without a dōjō (`sessions.rs:717-738`) |
| E7 | Run steering | `/api/runs/{id}/nudges` merges providers declaring `run_nudges` | Empty: genuinely no nudges |
| E8 | Entitlement | The manifest's `module` is checked at the existing enforcement points: API 403, MCP listing, nav (release-toggles spec, "Enforcement points"). `relayd` also verifies the signed manifest itself through `sensei-foundation` | Module off: nav and tools hidden |

### dōjō

| # | Extension point | Generic form | Without relay |
|---|---|---|---|
| X1 | Add-on routes and pages | An add-on registry table (`dojo.addons`: id, title, base URL, module, nav). Relay runs its own Worker on an add-on route prefix and shares dōjō auth (the Supabase JWT and `dojo.owns_membership`) | No relay nav or routes |
| X2 | Inbox sources | The `/you` inbox renders items from registered sources: a generic item contract, with a source URL or table | The inbox shows host items only |
| X3 | Add-on schema in Supabase | Relay's own dbd project targets the dōjō DB and adopts `dojo.relay_*` there (`--adopt-from`). Its FKs and RLS point at `dojo.memberships`, `dojo.workspaces` and `dojo.owns_membership` (relay → dōjō) | Tables absent |
| X4 | Entitlement | `dojo.feature_toggles` + the plan catalogue (`staging.plan_modules`, `design.yaml:140-143`) + vouchers. Relay's project seeds its own module and plan rows | Module off: routes 403, nav hidden |
| X5 | Admin tiles, notifications | Add-on health tiles; the push channel (c3) | Not shown |

**Enable and disable.** Relay is one paid module, `relay`, owned and seeded by the add-on. It is on when the plan or a
voucher grants it and the signed manifest agrees, per the release-toggles spec. The daemon learns per-tenant grants
through the existing push-down. When the module is off:
- `relayd` refuses with 403 `feature_disabled`.
- Each host hides the add-on's nav and tools.
- Uninstalling removes the manifest and, in sensei, every trace of relay.

---

## 4. Repo graph

```mermaid
graph LR
  relay[sensei-relay, private] --> core[sensei-core, private]
  relay --> sensei[sensei, public]
  relay --> dojo[dojo, private]
  dojo --> sensei
  dojo --> core
  sensei --> core
```

| Edge | What crosses |
|---|---|
| relay → sensei-core | `sensei-model` and `sensei-foundation` at a core tag (registry type, toggles, paths, schema deploy); the published views |
| relay → sensei | UI packages (`@sensei/ui`, the `@sensei/state` base, glyphs); the registry, MCP forwarding and event contracts |
| relay → dōjō | Its auth, add-on, inbox and entitlement contracts; FKs and RLS onto `dojo.memberships`/`workspaces`; dōjō UI kit components (Q5) |
| dōjō → sensei, core | `@sensei/*` packages (`dojo/svelte.config.js:31-38`); the dōjō schema and `dojo-protocol` |
| sensei → core | Unchanged |

There are no edges into relay. A topological order exists (core, sensei, dōjō, relay), so the graph is **acyclic**.

The phone wire types (a14) leave `dojo-protocol` for relay. The run status and step state (b1, b2) move into
`sensei-model`.

### Shape of the add-on

The relay repo holds:
- `relayd`: one binary with the crew API and SSE, the workers, the phone publisher, and the drive (if c1 = a). It
  uses the same local Postgres and listens on its own port.
- Two dbd projects, or one project with two targets: local (`relay`, `relay_archive`, run-mirror map) and dōjō
  (`dojo.relay_*` adopted).
- The dōjō add-on Worker and pages.
- The desktop UI.
- A marketplace plugin (gate hook, session-start text).
- A tap formula.

Binaries publish to a public release-only repo, because a private repo's assets cannot be fetched anonymously (plan
constraint 1).

### Rejected alternatives (short)

- **In-process plugin linked into `senseid`.** Public `senseid` would link private crates, and relay's API needs
  `AppState`: a two-way edge.
- **Relay with its own database.** It breaks "rely on the existing local sensei db" and adds runtime HTTP reads.

---

## 5. Slice plan

Each slice ships on its own, inside this monorepo until S9. Each starts with a red guard in the style of
`architecture.rs`: a named target, a breaking mutation in the doc comment, and a ratchet that only goes down.

| # | Slice | Red guard first |
|---|---|---|
| S1 | **Ratchet** over the §1.3 identifiers, comments and tests stripped. Rust count, plus a TS count (app, packages, dōjō) and a DB count (`database/` outside relay folders). | `hosts_name_no_relay`, three ceilings measured in this slice. Breaking mutation: add `dojo_protocol::relay` to a task handler. |
| S2 | **Host renames (b1, b2, b6, b7).** `RunStatus`, `StepState` into `sensei-model`. A host module id for runs, playbook and planner. | `the_model_names_no_relay_status`; the toggles test asserts no host route maps to a `relay*` module. |
| S3 | **Read contract (E4).** Relay's five core reads go through published views. | `the_relay_store_reads_only_its_schemas_and_published_views`; a core column pin. |
| S4 | **Relay crates in the workspace:** `sensei-relay-store` (a2, a7 helpers; S4a done), `sensei-relay-engine` (a3 crew workers; S4b done). `sensei-store` drops relay; the engine drops the crew workers and the relay store. The phone line (a9-a11, a13, c1) follows the S5 seams it needs. | `the_relay_store_is_its_own_crate`, `the_relay_crew_workers_are_their_own_crate`. |
| S5 | **Generic seams in sensei (E1, E2, E3, E5, E6, E7, E8)** with a fake test service, before relay uses them. Add-on schedules come through E1 too: `SCHEDULABLE`, the `sensei.schedules` seed and Operations → Schedules learn a registered service's schedules, so the host stops naming `relay_health`, `relay_janitor`, `relay_lease` (one source the screen still shows, not a parallel `relay.schedules` it cannot see). | `sensei-mcp` lists a fake service's tool; `/hook/gate` asks a fake decider and fails open without one; app nav renders a registry entry. |
| S6 | **`relayd`.** It serves a4/a5, its UI (a8), the phone publisher and the gate decider. `senseid`, the CLI and the app lose the relay code in the same slice. | `senseid_names_no_relay`, `mcp_names_no_relay_tool`, app nav spec. The Rust ratchet reaches 0. |
| S7 | **Local schema as relay's dbd project.** It adopts from `sensei`; then core drops relay and the run-mirror column moves. Adopt first, never prune first. | `core_schema_names_no_relay` (`foundation/src/schema.rs` tests); a fresh DB deploys core then relay with zero diff. |
| S8 | **dōjō seams (X1-X5) + relay's dōjō project.** Relay's pages and Worker move under the add-on prefix; the `/you` inbox reads sources; the host keeps c3 renamed. | `dojo_names_no_relay` (TS + `database/` dōjō scope); the dōjō e2e passes with the relay module off. |
| S9 | **Repo cut.** `git filter-repo` into private `sensei-relay`; git deps on the core tag; release-only public repo, tap and plugin. | Core: `the_core_names_nothing_public` also forbids `sensei-relay*`. Relay: no manifest names `senseid`/`sensei-cli`/`sensei-mcp` crates. |

The dōjō split (plan step 6) and S8 interact. If dōjō leaves first, S8 runs across two repos (relay → dōjō at a tag).

---

## Decisions (user, 2026-12-03)

| Question | Decision |
|---|---|
| Q1, c1: run drive | **Relay (paid).** Free sensei keeps run records and the plan and execute skills. |
| Q4: dōjō mount | **Relay's own Worker** on an add-on route prefix, sharing dōjō auth; the inbox is fed through a source contract. |
| Q9: relay absent | **Hidden.** Hosts list only what the registry holds; no host names relay. |
| Order | **All relay slices in this monorepo first** (S1–S8, dōjō's seams included), behind `make check-split`; then core, sensei, dōjō and relay are cut in one coordinated export. Nothing goes public before relay has left the shell. |

Taken as recommended unless the user says otherwise: Q2 relay-only, Q3 Web Push becomes a dōjō channel, Q6 adopt
`dojo.relay_*` in place, Q7 drop the unused Supabase `relay` schema, Q8 one paid module `relay`. Still open, needed by
S9: Q5 (dōjō kit components for relay's pages) and Q10 (release-only repo, `relayd` lifecycle and port).

## 6. Open questions

1. **c1, the run drive:** is autonomous driving part of paid relay? **Recommend:** yes. Free sensei keeps run records
   and the plan and execute skills.
2. **c2, the local hard-block classifier:** relay-only, or a free local safety check that can block without a dōjō?
   **Recommend:** relay-only for now.
3. **c3, Web Push:** make it a dōjō notification channel, renamed? **Recommend:** yes.
4. **dōjō add-on mount (X1, X2):** relay as its own Worker on an add-on route prefix, sharing dōjō auth, with the inbox
   fed through a source contract? Or relay pages compiled into the dōjō build (which would make dōjō depend on relay)?
   **Recommend:** its own Worker.
5. **relay → dōjō UI kit:** relay's dōjō pages use dōjō's kit components (`lib/components/kit`). Should dōjō publish
   them as a package, or should they move to `@sensei/ui`?
6. **Existing `dojo.relay_*` data:** adopt in place under relay's dōjō dbd project (keeping the `dojo.` names), or move
   to a `relay` schema in Supabase with a migration? **Recommend:** adopt in place.
7. **The planned `relay` schema in Supabase** (`design.yaml:118-134`, unused): drop it from the core now? **Recommend:**
   yes. Relay's project adds it when #427 lands.
8. **Module naming:** one paid module `relay`, or split crews and phone? And which host module id replaces
   `relay-runs-autonomy` for runs, playbook and planner?
9. **What hosts show when relay is absent:** nothing (hidden), or a disabled entry naming the plan that unlocks it? The
   release-toggles spec hides OFF modules; an upsell entry would make the host name relay.
10. **Release and lifecycle:** confirm a public release-only repo for relay binaries. Who installs and starts `relayd`
    (its own formula and launchd plist)? Which port?
11. **Ordering against the dōjō move:** do S8 before or after dōjō gets its own repo?
