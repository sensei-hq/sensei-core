# Relay as its own app, in its own repo (spec, 2026-12-03)

Status: **design, not built.** No code changes yet.
Decided by the user (2026-12-02/03):
- The repos split into `sensei-core` (private), `sensei` (public shell) and dōjō (private).
- Dependencies run one way: dojo → sensei → sensei-core. No two repos may depend on each other.
- Relay goes to its own private repo as a **separate app**. That covers its crate, store queries, workers, HTTP
  API, schema and UI. sensei talks to it over HTTP.

Builds on `docs/plan/2026-12-01-private-core-public-shell.md` and the guards in `crates/engine/src/architecture.rs`.

Every count below was taken in this worktree on 2026-12-03. The tools were `rg --no-ignore -g '!target' -g '!node_modules'`,
`find` and `wc -l`. "Prod" means the lines before a file's first `#[cfg(test)]`.

---

## 0. The finding that shapes everything: "relay" is two subsystems

Two unrelated things share the name. They share no code and no tables.

| | **R1: crew lanes** (the "Relay" screen) | **R2: remote relay** (dōjō phone line for automated runs) |
|---|---|---|
| What | Local crews: lanes register, claim tasks, review, merge through a gate | The daemon mirrors `activity.runs` to the dōjō. The phone shows progress and answers gates |
| Schema | `relay`, `relay_archive` (local DB) | `dojo.relay_sessions/segments/inbox` (Supabase); `activity.runs` (local) |
| Rust | `sensei-relay` crate; `store/pg_store/relay/*`; `engine/{relay_events, tasks/relay_*}`; `senseid/api/handlers/relay.rs` | `dojo-protocol/src/relay.rs`; `engine/{relay_drivers/*, dojo/relay_*}`; `publish_run`, `publish_segments`, `advance_run`; `sessions::hook_gate` |
| Clients | 28 MCP `relay_*` tools, `sensei relay` CLI, app `/relay` screens | dōjō `/you` inbox + `/v1/t/{origin}/{org}/relay/*` Worker routes; plugin `gate` hook |

Evidence that they do not touch:
- R1 production code names no `dojo` or `activity` table. The only hits are tests (`crates/senseid/src/api/handlers/relay.rs:7503,7517`; the test module starts at `:2219`).
- R1's only dōjō mention is the `RelaySurface::Dojo` enum value (`crates/relay/src/lib.rs:201,408`).
- R2 code names no `relay.` table. `crates/engine/src/{relay_drivers,dojo/relay_*}` import `dojo_protocol::relay` and `sensei_model`, never `sensei_relay` (see §1.3).

The user's engine figure (~3.1k lines) mixes both: R1 is 1,114 lines, R2 is 2,017.

**Recommendation:** "the relay app" is R1, all of it. R2 stays where it is, because it is the automated-run engine's
line to the dōjō (see §2.3 and Q1).

---

## 1. Verified inventory

### 1.1 Sizes

| Layer | R1 files / lines (prod) | R2 files / lines |
|---|---|---|
| Pure crate | `crates/relay`: 6 src + Cargo, 4,723 (2,600 prod) | `crates/dojo-protocol/src/relay.rs`: 808 |
| Store | `crates/store/src/pg_store/relay/*` (13 files, 17,228) + `relay_janitor.rs` (262); 17,490 total, 9,350 prod | `pg_store/runs.rs` 578 (named "runs", not relay) |
| Engine | `relay_events.rs` 115, `tasks/relay_health.rs` 239, `tasks/relay_janitor.rs` 462, `tasks/relay_lease_sweep.rs` 298; 1,114 total, 797 prod | `relay_drivers/*` 1,042, `dojo/relay_*` 975; 2,017 |
| API | `api/handlers/relay.rs` 7,826 (2,218 prod), `store_tests/relay_gate_tests.rs` 77 | `sessions.rs` `hook_gate` (`:574`), `runs.rs` 857 |
| MCP | 28 tools in `crates/mcp/src/lib.rs` (tool dispatch at `:698`, `:841`, `:1165-1190`), `main.rs:241,371,600`; tests `crates/mcp/tests/relay_*.rs` 3 files, 396 | `start_run`, `pause_run`, `register_plan` (`lib.rs:1018-1072`) |
| CLI | `sensei relay` (`crates/cli/src/main.rs:115-116,373,1716-1761`) | none |
| DDL | 37 files, 1,153 lines: 11 enums, 11 tables, 8 views in `relay`; 7 tables in `relay_archive` | 8 files, 208 lines: `ddl/{table,enum,function}/dojo/relay_*` |
| Policies / apply / SQL tests | 26 / 2 / 17 (3,364 lines) | 3 / 0 / 3 |
| App | `app/src/**/relay*`: 96 files, 10,585 (58 non-test, 3,978); `app/e2e`: 14 files, 2,432 | none |
| packages | `packages/state/relay/`: 32 files, 8,348 | none |
| dōjō | `dojo/src/**/relay*`: one spec only (`lib/relay/shared-state.spec.svelte.ts:19-20`) | 63 files case-sensitive, 67 / 8,228 lines case-insensitive |

The user's "~96 DDL files" is all of `database/` under a relay path: 45 DDL, 29 policies, 2 apply, 20 tests. Of
those, 14 are R2's `dojo.relay_*`.

### 1.2 R1 outbound edges (what relay calls)

**Crates.** `crates/relay/Cargo.toml` depends on `sensei-model` and `sensei-foundation`, both core.

| Call | Site |
|---|---|
| `sensei_model::agent_spawn::{AgentCommand, AgentOutput, run_agent}` | `crates/relay/src/gate.rs:17` |
| `sensei_model::paths::sensei_dir` | `gate.rs:137` |
| `sensei_foundation::util::which_binary` | `gate.rs:243,347` |
| `sensei_model::git::command` | `gate.rs:480` (test) |
| `sensei_model::model::catalogue::CatalogueNames` | `host.rs:7` |
| `sensei_model::secret_scan::scan` | `lib.rs:354` |

**Store.** Five production reads leave the `relay` schemas.

| Read | Site |
|---|---|
| `sensei.tracker_tasks`, `sensei.trackers`, `sensei.tracker_task_keys` (ticket → backlog item) | `pg_store/relay/backlog.rs:120-124,155` |
| `sensei.workspaces` (crew workspace names) | `pg_store/relay/rows.rs:364` |
| `sensei.folders`, `sensei.repositories` (janitor git roots) | `pg_store/relay_janitor.rs:13-14` |
| `PgStore::catalogue_names` → catalogue words | `pg_store/relay/mod.rs:1188` → `pg_store/assistant_catalogue.rs:31-34` |
| `super::PgStore` + `self.pool()` | `pg_store/relay/mod.rs:18`, `pg_store/mod.rs:764` |

Test-only: `insert into sensei.personas` at `pg_store/relay/lanes.rs:1226` (the tests start at `:793`) and
`test_support::create_test_folder` at `relay_janitor.rs:138`.

**Engine workers.**

| Call | Site |
|---|---|
| `sensei_store::pg_store::PgStore`, `pg_store::relay::{RelaySweepReport, RelaySweptTask}` | `tasks/relay_lease_sweep.rs:19-20` |
| `crate::tasks::ticker::run_scheduled`, which reads `sensei.schedules` | `relay_lease_sweep.rs:183`, `relay_janitor.rs:279`, `relay_health.rs:180` |
| `crate::notifications::{Notifier, DesktopNotifier, NotifyLevel}` | `relay_health.rs:137,162`, `relay_janitor.rs:282`, `relay_lease_sweep.rs:186` |
| `sensei_model::model::events::{StateEvent, LaneChange, RunChange}` | `relay_events.rs:10`, `relay_lease_sweep.rs:16` |
| `sensei_foundation::config::try_home_dir` | `relay_health.rs:39` |

**API.**

| Call | Site |
|---|---|
| `crate::api::state::AppState` (uses `pg`, `event_tx`, `streams`) | `handlers/relay.rs:58` |
| `crate::api::stream::{parse_cursor, allows_entity, framed_stream, heartbeat}` (the SSE framework) | `handlers/relay.rs:1899-1914` |
| `sensei_engine::relay_events::*`, `sensei_engine::tasks::relay_health::gate_claims` | `handlers/relay.rs:59,434,462` |
| `PgStore::launch_repo_path`, `PgStore::relay_catalogue` (non-relay store file) | `handlers/relay.rs:2003-2008` |

**UI.**

| Call | Site |
|---|---|
| `@sensei/ui` | 13 files, e.g. `app/src/lib/relay/RelayScreen.svelte:15` |
| `@sensei/state` base (`result`, `event-manager`, `source`, `stage`) | `packages/state/relay/client.ts:4-5`, `relay-state.svelte.ts:15-16`, `entity-states.svelte.ts:7` |
| App-local modules: `$lib/glyphs`, `$lib/glyph-vocabulary`, `$lib/open-external.js` (Tauri opener), `$lib/storage-keys.js`, `$lib/appstate.svelte.js` (`port`), `$lib/api.js` (`failureReason`) | `QueueRow.svelte:8`, `TaskHeader.svelte:6`, `lane-view-store.ts:5`, `routes/(observatory)/relay/+page.ts:2,9` |
| Daemon HTTP: `GET/POST /relay/*` (13 calls), SSE `GET /api/relay/events` | `packages/state/relay/client.ts:76-106` |
| No Tauri `invoke` | — |

### 1.3 R1 inbound edges (what calls relay)

Rust and Cargo: 18 files outside relay's own files name it in production. Found with the identifiers
`sensei_relay`, `pg_store::relay`, `relay_{lease,janitor,health,events}`, `/api/relay`, `"/relay/`, `relay(_archive).x`,
`StreamKind::Relay`, `is_relay_family`, `relay_catalogue`, `LaneChange` and `RunChange`. The CLI was added by hand.

| Site | Edge |
|---|---|
| `crates/store/Cargo.toml:11,16,38`; `engine/Cargo.toml:11,27,139`; `senseid/Cargo.toml:19,128` | depend on `sensei-relay` |
| `store/src/pg_store/mod.rs:610-611` | `pub mod relay; pub mod relay_janitor;` |
| `store/src/pg_store/assistant_catalogue.rs:121-200` | `relay_catalogue`; `launch_repo_path` reads `relay.crews` (`:198`) |
| `engine/src/lib.rs:39`, `engine/src/tasks/mod.rs:46-48`, `engine/src/architecture.rs:75` | module declarations |
| `engine/src/toggles.rs:343` | `/api/relay/` → module `relay-runs-autonomy` |
| `model/src/model/events.rs:186-450` | `LaneChange`, `RunChange`, `StateEvent::relay_*`, `is_relay_family` |
| `model/src/model/task/schedule.rs:39-41` | schedule names |
| `senseid/src/api/routes.rs:35,100-144` | 44 relay routes |
| `senseid/src/api/server.rs:665-679` | spawns the three workers, `GitGateRunner` |
| `senseid/src/api/stream.rs:241,253` | `StreamKind::Relay` |
| `senseid/src/api/handlers/scheduled_tasks.rs:66-74` | schedule descriptions |
| `mcp/src/lib.rs`, `mcp/src/main.rs` | 28 tools |
| `cli/src/main.rs:115-116,373,1716-1761` | `sensei relay` |

TypeScript:

| Site | Edge |
|---|---|
| `app/src/routes/(observatory)/observatory-nav.ts:96-97` | nav link `/relay`, gated by `relay-runs-autonomy` |
| `app/src/routes/(workspace)/workspace/[id]/workspace-sidebar-view.ts:23` | sidebar section `relay` |
| `app/src/lib/preview/dev.ts:3` | the dev preview re-exports the relay catalogue |
| `app/src/lib/storage-keys.ts:41` | `relayLaneView` key |
| `packages/state/index.ts:15-150` | re-exports the relay domain |
| `dojo/src/lib/relay/shared-state.spec.svelte.ts:19-20` | a spec reaches into `packages/state/relay/fixtures.js` |

Database and distribution:

| Site | Edge |
|---|---|
| `database/design.yaml:118-134` | `relay` + ten enums in the `dojo` scope |
| `database/design.yaml:212,220` | relay apply hooks |
| `database/import/staging/schedules.jsonl:18-20` | three schedule rows |
| `ddl/procedure/staging/import_finding_classes.ddl:11-18` | the staging seed writes `relay.finding_classes` |
| `marketplace/plugins/sensei/hooks/session-start:138-149` | lane registration guidance |

No non-relay **feature** reads relay data. The inbound edges are wiring (routes, spawns, module declarations),
shared plumbing (events, stream, schedules, toggles) and one helper that belongs in relay (`launch_repo_path`).

### 1.4 Database coupling

| Check | Result | Evidence |
|---|---|---|
| FK relay → other schema | **none** | every `references` in `ddl/table/relay{,_archive}` targets `relay.*`; 16 FKs, all internal (e.g. `tasks.ddl:38-42`) |
| FK other schema → relay | **none** | `rg 'references\s+relay' database/ddl` outside relay: 0 hits |
| Soft refs (plain uuid, no FK) | `workspace_id` | `relay/crews.ddl:10`, `items.ddl:9`, `runs.ddl:17`, `tasks.ddl:16`; three in `relay_archive` |
| Views across schemas | none leave `relay`/`relay_archive` | 8 views, `search_path to relay, extensions`, `security_invoker` (e.g. `view/relay/now.ddl:11`) |
| Functions/procs/triggers in relay | none | — |
| Cross-schema writer | 1 | `staging.import_finding_classes` → `relay.finding_classes` (`ddl/procedure/staging/import_finding_classes.ddl:16`) |
| Types across schemas | none | relay DDL uses only `relay.*` types; no other schema uses a relay enum |
| RLS | 17 SELECT policies `to authenticated` on the JWT `sub` | e.g. `policies/relay/crews.sql:7-9`; `finding_classes` open read |
| Grants | `apply/after/relay_api_grants.sql` | `usage on schema relay` to `anon, authenticated, service_role`; no-op without the schema |
| Roles | shared | `apply/before/roles.sql:35-40` |
| Second plane | relay is also in the dōjō scope ("one schema, both planes") | `design.yaml:118-134`. Unused today: Supabase exposes only `public, graphql_public, dojo` (`supabase/config.toml:17`); dōjō code never queries `relay.*`. The sync it prepares is planned (`packages/state/relay/sources/realtime.ts:1-6`, #421/#427) |
| Scope gaps | `relay.limit_scope` not in the dōjo scope; `relay_archive` in no scope's includes | `design.yaml:123-132`; `enum/relay/limit_scope.ddl:5` |
| Seed | finding classes go through shared `staging` | `import/staging/finding_classes.jsonl` (12 rows) |

R2's coupling, for contrast:
- `activity.runs.workspace_id references sensei.workspaces(id)` (`ddl/table/activity/runs.ddl:5`).
- `activity.runs.dojo_session_id` is a plain uuid that names `dojo.relay_sessions` (`runs.ddl:53-54`).
- `dojo.relay_*` reference `dojo.memberships` and `dojo.workspaces` (`relay_sessions.ddl:5,21`).
- RLS goes through `dojo.owns_membership`.
- `sensei.run_status` uses `dojo_protocol::relay::RelayRunStatus` (`crates/model/src/runs.rs:9-16`, `store/src/pg_store/mod.rs:16`).

### 1.5 Wire types today

| Types | Lives in | Used by |
|---|---|---|
| R1 Rust: envelope, task state machine, errors, codenames | `sensei-relay` (`crates/relay/src/{lib,envelope,plan,decision_schema}.rs`) | store, engine, senseid only |
| R1 TS: `RelayNow`, `RelayQueue`, … | `packages/state/relay/types.ts` | app; one dōjō spec |
| R1 MCP JSON | hand-built in `crates/mcp/src/lib.rs` | `sensei-mcp` links no relay crate (`crates/mcp/Cargo.toml` names only bootstrap and foundation) |
| R2: `RelayRunStatus`, `RelaySegment`, `RelayInboxItem`, … | `dojo-protocol/src/relay.rs` | model `runs.rs:16`, store `mod.rs:16`, `runs.rs:212`, engine (`run_watchdog.rs:35`, `plan_graph.rs:18`, `dojo/client.rs:11`, `advance_run.rs`, …), senseid (`runs.rs:24`, `sessions.rs:488`) |

---

## 2. The core problem

### 2.1 What makes R1 one-way today: a short list

1. **Wiring sits in the shell.** That is the 44 routes, three worker spawns, a stream filter and the schedule
   descriptions (§1.3). Removing these is cheap.
2. **Shared plumbing names relay.**
   - `StateEvent` carries relay constructors and `is_relay_family` (`events.rs:186-450`).
   - The schedule list names three relay jobs (`schedule.rs:39-41`, `schedules.jsonl:18-20`).
   - The toggle router names `/api/relay/` (`toggles.rs:343`).
   - The core must drop these names and offer generic hooks instead.
3. **Relay reads core tables.** That is five SQL reads (§1.2). The direction relay → core is allowed. What is missing
   is a **stable read contract**, so a core release cannot silently break relay.
4. **Relay's store is `impl PgStore`.** Its 9,350 production lines are methods on the core store type, and it uses
   `PgStore::catalogue_names`. It needs its own store type over a `PgPool`.
5. **The API borrows the daemon's `AppState` and SSE framework** (`handlers/relay.rs:58,1899-1914`). A separate
   process needs its own state, event bus and SSE.
6. **The UI borrows app-local modules.** It uses glyphs, glyph vocabulary, the opener, storage keys and the port
   (§1.2). These live in `app/`, not in a package.
7. **The schema is in one dbd project** and is seeded through the shared `staging` schema.

There are no FKs, no cross-schema views and no shared types. **R1 is loosely coupled.**

### 2.2 Why a separate process

- A linked plugin needs the public `senseid` to link the private relay crates. Public CI would then need a relay
  deploy key.
- Relay's API layer needs the daemon's `AppState` and stream. A relay crate that names `senseid` types while
  `senseid` links it is the cycle the user rejected.
- A separate process removes both: the daemon links nothing of relay, and relay links only core crates.

### 2.3 Why R2 does not move with it

R2 is a projection of the core's automated-run engine:
- `activity.runs` has an FK to `sensei.workspaces`.
- It feeds `advance_run`, `run_watchdog`, `plan_graph` and the `start_run`/`pause_run`/`register_plan` MCP tools.
- The hook gate uses the gateway (`sessions.rs:619-643`) and session ingestion.

Moving R2 would drag the run engine out of core. Its dōjō half (the pages, Worker routes and `dojo.relay_*`) already
belongs to the dōjō repo. Its wire contract stays in `dojo-protocol` (core), which both sides use. See Q1.

---

## 3. Candidate designs

```mermaid
graph LR
  dojo[dojo repo] --> sensei[sensei public]
  sensei --> core[sensei-core]
  relay[sensei-relay repo] --> core
  relay -. UI packages only .-> sensei
```

### D1 (recommended): `relayd`, a separate process on the same Postgres, with its own dbd project

| Aspect | Design |
|---|---|
| Repo graph | `sensei-relay` → `sensei-core`: Rust git deps at a core tag, on `sensei-model` and `sensei-foundation` (not `sensei-store`). `sensei-relay` → `sensei` for UI npm packages only (`@sensei/ui`, `@sensei/state` base, glyphs). Nothing depends on `sensei-relay`. Acyclic. |
| Process | `relayd` binary on its own port. It holds the 44 routes, its own SSE `/api/relay/events`, the three workers and its own scheduler. It connects to the daemon's Postgres; the URL comes from `sensei-foundation` config. |
| Discovery | A **generic service registry** owned by core. `sensei-foundation` defines a `ServiceManifest` (name, base URL, UI path, nav title and glyph, toggle module, MCP tool manifest URL). `relayd` writes `~/.sensei/services/relay.json` on start. sensei names no relay; it reads manifests. |
| MCP (28 tools) | `relayd` serves `GET /mcp/tools` (schemas) and `POST /mcp/call/{tool}`. `sensei-mcp` merges the tools of every registered service and forwards calls with a per-tool timeout, so the long hold of `relay_wait_for_task` (`main.rs:371,600`) still works. Tool names stay `relay_*` under the `sensei` server, so nothing changes for users. The builders in `mcp/src/lib.rs` move to `relayd`. |
| CLI | `sensei relay` becomes `sensei-relay status` (the relay binary). Or the CLI lists registered services generically (Q6). |
| App screens | The relay UI (the `app/src` relay files plus `packages/state/relay`) becomes `ui/` in the relay repo. It is built static and served by `relayd`. The app adds a nav entry from the registry and opens the UI in a Tauri window. The UI calls same-origin, so `appState.port` goes away. |
| dōjō relay pages | R2. They stay with the dōjō. |
| Hook gate | R2. It stays in the daemon. |
| Crew lanes | All in `relayd`. |
| Schema | Its own dbd project `relay` (`schemas: relay, relay_archive`) in the **same database**. dbd 0.27.10 supports several projects per database: `reconcile --prune` never drops "another project's table", and `--adopt-from <OWNER>` takes over entities (`dbd reconcile --help`). `relayd` embeds and deploys it, as `sensei-foundation` does (`foundation/src/schema.rs:6-13`). The finding-classes seed moves to relay's own staging. The apply hooks (`relay_api_grants.sql`, `relay_archive_fks_loosened.sql`) move. The roles stay core (`roles.sql`); relay's apply-before requires them. |
| Core reads | Core publishes generic, relay-agnostic read views in a published schema. `export` already exists for projections (`database/ddl/view/export/*`). Relay reads only those. A core test pins their columns as a public contract. |
| Events, schedules, toggles | Relay owns its event constructors (moved out of `events.rs`) and its bus. Schedules live in `relay.schedules`, with relay's own ticker. The toggle check uses foundation's signed manifest; module `relay-crews` already exists (`foundation/src/toggles.rs:142`). |
| Release | Tag `relay-vX.Y.Z`, pinned to `core-vA.B.C`. Binaries must be fetchable anonymously, and private-repo assets are not (plan constraint 1), so they publish to a public release-only repo (Q4). Relay ships its own tap formula and marketplace plugin (hooks text). |
| Tests | Relay store tests deploy core's embedded schema (from the `sensei-foundation` dep), then relay's project. `relayd` HTTP tests replace the `handlers/relay.rs` tests (5,608 test lines). MCP forwarding is tested in `sensei-mcp` against a fake service. The relay e2e (14 files) moves and drives `relayd` + UI. A contract test in relay runs against each new core tag. |
| Size | Mostly moves: 31.6k Rust lines with tests (crate 4,723 + store 17,490 + engine 1,114 + handler 7,826 + gate tests 77 + MCP tests 396), plus the MCP tool builders; 21.4k TS lines (app 10,585 + state 8,348 + e2e 2,432); 82 DB files. New code: a `RelayStore` type (mechanical rename of `impl PgStore`), the `relayd` main (config, port, CORS, bus, scheduler, registry write), the core read views, the generic registry plus MCP forwarding in sensei, and the app's registry-driven nav. Roughly 2–3k new lines. |

### D2: `relayd` with its own database

The same as D1, except relay gets its own Postgres DB and reads core data over the daemon's HTTP API.

| For | Against |
|---|---|
| Full isolation: no shared DB, separate backup and restore, and no `export`-view contract. | Breaks "one Postgres database". It adds a runtime call relay → daemon for tickets, workspaces, git roots and the catalogue, so relay fails when the daemon is down. Two DBs to provision on install. The backlog's ticket lookup (`backlog.rs:117-155`) becomes an HTTP round trip inside a transaction. |

Not recommended.

### D3 (rejected): in-process plugin linked into `senseid`

Relay crates would register routes, workers, MCP tools and schema through traits at startup. The public `senseid`
would link private relay crates, so public CI needs relay, and relay's API needs `AppState` and the stream from
`senseid`: a two-way dependency. A plugin ABI or dynamic loading could break that, but it adds cost for no gain over
HTTP. Rejected by the user (2026-12-03).

**Recommendation: D1.**
- It keeps one Postgres.
- It has no build-time edge into sensei except UI packages.
- No user-visible MCP names change.
- R1's measured coupling is wiring and plumbing, not data.

---

## 4. Slice plan

Each slice ships on its own, inside this monorepo, until S8 cuts the repo. Each starts with a red guard in the house
style of `architecture.rs`: a test that names the moved thing, a breaking mutation in its doc comment, and a ratchet
where a count must only go down.

| # | Slice | Red guard first |
|---|---|---|
| S1 | **Ratchet.** Count production references to R1 identifiers outside relay's own files (the §1.3 regex). Measured 18 Rust/Cargo files today. Add the TS and DB sites as a second count. | `nothing_outside_relay_names_relay` (ceiling 18, may only go down). Breaking mutation: add `sensei_relay::` to a task handler. |
| S2 | **Core read contract.** Add generic views for tickets, workspace names, repository checkouts and catalogue words. Relay's five reads switch to them. | `the_relay_store_reads_only_its_schemas_and_published_views`: grep the relay store SQL for `sensei.`/`activity.`. Plus a core test pinning the view columns. |
| S3 | **Relay-only code moves into relay.** `relay_catalogue` and `launch_repo_path` (`assistant_catalogue.rs:121-200`); the relay event constructors and `is_relay_family` (`events.rs:186-450`) into `sensei-relay`; `StreamKind::Relay` filtering into the relay handler. | Ratchet lowered. `the_model_names_no_relay_event`. |
| S4 | **`RelayStore`.** New crate `sensei-relay-store` holds `pg_store/relay/*` and the janitor reads, over a `PgPool`. `sensei-store` drops its `sensei-relay` dep. | `the_relay_store_is_its_own_crate` (the shape of `the_store_is_its_own_crate`); `sensei-store` Cargo names no relay. |
| S5 | **Relay workers.** New crate `sensei-relay-engine` holds `relay_events`, `relay_lease_sweep`, `relay_janitor` and `relay_health`, with its own scheduler over `relay.schedules`. The three rows leave `sensei.schedules`. | `the_engine_names_no_relay`; `schedule.rs` and `scheduled_tasks.rs` drop relay names. |
| S6 | **Schema as its own dbd project.** `database/relay/design.yaml` (relay, relay_archive, own staging seed, own apply hooks). The first deploy adopts from `sensei` (`--adopt-from`); then core's design drops relay, including the dōjō-scope entries (Q3). **Order is load-bearing:** adopt first, prune never, or core's prune would drop tables it still owns. | `core_schema_names_no_relay` in `foundation/src/schema.rs` tests; a relay test that a fresh DB deploys core then relay with zero diff. |
| S7 | **`relayd` + service registry + MCP forwarding + UI.** The `relayd` binary serves the API, SSE, workers and static UI, writes its manifest, and deploys its project. `sensei-mcp` forwards registered tools. The app nav reads the registry. `senseid` loses the routes, spawns and handler; the CLI command moves. Clients move in the same slice, so no superseded path stays. | `senseid_names_no_relay` (routes, server, Cargo); `mcp_names_no_relay_tool` (tool names come only from manifests); an app spec that the nav has no hard-coded `/relay`. Ratchet reaches **0**. |
| S8 | **Repo cut.** `git filter-repo` the relay paths into private `sensei-relay` (history kept). Git deps go to the core tag and UI deps to sensei packages. Make targets for local CI. A release-only public repo, tap formula and marketplace plugin. | In core: `the_core_names_nothing_public` gains `sensei-relay*` crates as forbidden names. In relay: a test that its manifests name no `senseid`/`sensei-cli`/`sensei-mcp`. |

The S1 guard keys on R1 identifiers (`sensei_relay`, `pg_store::relay`, `relay.`/`relay_archive.` SQL, the
`/api/relay` and `/relay/` routes, the worker names). It does not key on the bare word "relay", because R2's names
(`relay_drivers`, `dojo::relay_*`, `dojo_protocol::relay`) stay by design. Q2 covers renaming them.

---

## 5. Open questions

1. **R2 scope.** Confirm "the relay app" is R1 (crew lanes) only. R2 (the dōjō phone line: runs, hook gate,
   `dojo.relay_*`) stays with the core run engine and the dōjō. **Recommend: yes.** Moving R2 drags out `activity.runs`
   and the run engine.
2. **Rename R2** so "relay" means one thing? Options: rename Rust modules only (`relay_drivers` → `run_drivers`,
   `dojo::relay_*` → `dojo::remote_*`), or also `dojo_protocol::relay` and the `dojo.relay_*` tables, which needs a
   Supabase rename. **Recommend:** Rust modules now, tables never.
3. **The dōjō plane of the relay schema** (`design.yaml:118-134`, unused today). Drop it from the split and let relay's
   own project add a dōjō scope when #427 lands? Or carry it now? **Recommend:** drop it now.
4. **Where relay binaries publish.** A private repo's assets cannot be fetched anonymously. **Recommend:** a public,
   release-only `sensei-relay-releases` repo, the tap pattern. Building relay inside sensei's release would add
   sensei → relay.
5. **relay → sensei for UI packages.** Is this edge acceptable, as a git or npm dep at a sensei tag? Or should
   `@sensei/ui`, the `@sensei/state` base and glyphs publish to npm first? The app-local glyph modules must move to
   `packages/` either way.
6. **CLI:** move `sensei relay` to `sensei-relay status`, or give the sensei CLI a generic `sensei services` listing?
   **Recommend:** move it.
7. **Desktop integration:** open the relay UI in a Tauri window on `relayd`'s origin, or in the system browser? A
   remote origin needs a Tauri capability for the opener (`QueueRow.svelte:8`).
8. **Service lifecycle:** who installs and starts `relayd`? Its own formula and launchd plist, or the public installer
   reading a manifest? And which port?
