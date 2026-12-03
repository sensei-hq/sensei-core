# Architecture zones and layers — why the diagrams show what they show (2026-12-01)

Two questions from the Zones and Structure diagrams of workspace `sensei`:

1. Why are modules in the **pain** (10) and **useless** (9) zones, with 2 at risk and 36 unplaceable, and what would
   change?
2. Why does the Structure diagram show layers with **reverse references**, and what should be done so calls run one
   way: `[data, models] ← data access ← workers ← APIs ← MCP | UX`?

All numbers are measured live on 2026-12-01 (`/api/workspaces/{sensei}/diagrams/zones`, `sensei.edges`, and the
source of `crates/senseid/src`).

## Part 1 — Zones

The Zones diagram plots Martin's abstractness `A` against instability `I` per module (`sensei.component_zones`):

- `A` = abstract types / types, where abstract means `interface`, `trait`, or a `class` something implements or
  extends;
- `I` = Ce / (Ca + Ce), counted from **placed** module-to-module edges (`sensei.module_edges`) plus external library
  calls;
- `pain` is far below the main sequence (stable and concrete), `useless` far above it (abstract and depended on by
  nothing).

### Finding: the zones are mostly measuring the index's gaps, not the design

| Zone | Count | What actually puts the modules there |
|---|---|---|
| pain | 10 | **6 of the 7 examined have zero placed outgoing calls.** `sensei-mcp` makes 675 calls, none placed; `senseid/toggles` 307; `senseid/dojo_client` 404; `dojo-protocol/relay` 111. With no measured Ce, `I = 0`; with no traits, `A = 0`; so every one sits at the pain corner. |
| useless | 9 | **TypeScript data shapes counted as abstractions, and dependents not counted.** `@sensei/desktop/lib` has 138 `interface`s (`AssistantStatus`, `HealthRow`, `Props`…) that nothing implements: they are data shapes, so `A` is inflated. It also has 1,010 placed inbound edges and **none from another module**: every route imports `$lib`, but those imports are not placed, so `Ca = 0` and `I = 1`. Routes and `source.spec` are entry points and tests, which by definition have no dependents. |
| risk | 2 | `session-report/facets`, `senseid/watcher`: the same undercount, less extreme. |
| unplaceable | 36 | 29 declare **no types** (function/component modules, Svelte components, route folders): `A` is undefined. 7 have types but **no placed edges** (e.g. `senseid/federation`): `I` is undefined. |

The cause underneath both pain and useless is the same one the index shows elsewhere: compiler placement mostly does
not land (#586). In this repository's checkouts, 118,927 call edges are `engine_not_run` against 9,858
compiler-placed; TypeScript calls in the main checkout are 2,007 `engine_not_run` against 131 placed. Couplings are
counted from placed edges only, so most modules look isolated, and an isolated module is pushed to a corner.

Two modules are in pain for a real, benign reason: `session-report/model` (its 8 calls are all placed) and the
`dojo-protocol` packages are **data and protocol types**: stable and concrete by design. Martin's metric treats every
stable concrete module as rigid; a module of plain data types is the textbook exception (like `String`), not a smell.

### What would change it

In order, because each step makes the next one's numbers meaningful:

1. **Land placement (#586).** Until cross-module calls are placed, `Ca`/`Ce` are undercounts and the zones cannot be
   trusted. Show the diagram's edge coverage beside it (the payload already carries `coverage`).
2. **Measure abstractness per language.**
   - TypeScript: an `interface` is abstract only when something `implements` it or it is used as a type parameter
     bound; a data-shape interface is concrete data.
   - Rust: a module whose types are all plain `struct`/`enum` with no `impl` behaviour beyond derives is a **data
     module**.
   - Place data modules in their own band rather than in pain.
3. **Leave entry points and tests out.** Routes, `main`, `*.spec` and test modules have no dependents by design;
   plotting them only fills the useless corner. `@sensei/state/source.spec` appearing as a component is a bug in the
   universe query (spec files should never be components).
4. **Compute on a complete index.** The main `sensei` checkout was mid re-index while this was measured. The payload
   should say when the scope is incomplete, as code reads now do.

After 1–4, re-measure. Genuine pain candidates are modules with real behaviour that many others depend on directly:
expect them among `senseid/db`, `senseid/indexer` and `senseid/api` once their edges are placed. Those are the ones
worth redesigning, and the data does not show them yet.

## Part 2 — Layers

### How the diagram derives layers today

The Layers view does **not** check an intended layering. `analysis/layering.rs` infers one: it collapses each set of
mutually dependent modules into one node, ranks the rest by longest path, and marks `up` the edges that close a
cycle. Its own comment notes that a declared layering ("does the measured structure match the one you intended") was
never built, and the mockup's layering is marked illustrative. It also runs on placed edges only, about 8% of Rust
calls today.

So for this analysis the dependency graph was rebuilt from what the compiler itself checks: every `crate::<module>`
path in `senseid`'s production source (test modules excluded).

### Finding 1: the daemon's core is one tangle

69 top-level modules, 1,415 production cross-module references. **30 modules form a single cycle**: `db`, `indexer`,
`tasks`, `api`, `analysis`, `relay`, `dojo`, `dojo_client`, `tracker`, `transcript`, `assistants`, `libraries`,
`watcher` and 17 more can all reach each other. That is why no clean layering can be drawn.

### Finding 2: 190 of 1,415 references (13%) point upward

With modules assigned to the intended layers:

- **L0 model and pure logic:** `types`, `ir`, `graph_facts`, `resolution`, the pure cores (`relay`, `runs`,
  `run_limits`, `playbook`, `governance`, `stance`…), and shared utilities (`paths`, `net`, `http`, `git`, `config`…);
- **L1 data access:** `db`;
- **L2 domain services:** `indexer`, `analysis`, `tracker`, `transcript`, `dojo`, `dojo_client`, `federation`,
  `libraries`, `adapters`, `code_read`…;
- **L3 workers:** `tasks`, `watcher`;
- **L4 API:** `api`;
- **L5 entry:** `main`. `sensei-mcp` and the app are separate processes that reach the daemon over HTTP, so they
  already sit above it.

| Upward edge | References | Module pairs | Largest |
|---|---|---|---|
| L1 db → L2 domain | 73 | 13 | `db → tracker` 13, `db → assistants` 12, `db → indexer` 9, `db → transcript` 9, `db → sdlc` 9 |
| L3 workers → L4 api | 43 | 1 | `tasks → api`, 20 files |
| L2 domain → L3 workers | 39 | 11 | `indexer → tasks` 10, `transcript → tasks` 9 |
| L2 domain → L4 api | 14 | 6 | `targets → api` 4, `collective → api` 4, `dojo → api` 3 |
| L1 db → L3 workers | 7 | 1 | `db → tasks` |
| L0 → L2 / L4 / L1 | 10 | 9 | `languages → indexer` 2, `relay → api` 1, `stance → api` 1 |
| L1 db → L4 api | 4 | 1 | `db → api` |

### Why they happen: five causes

1. **Model types are declared where they are first used, not at the bottom.** 41 of the data layer's 51 references
   into domain modules are types: `transcript::TranscriptTurn`, `assistants::catalogue::CatalogueNames`,
   `tracker::Estimation`, `collective::inbox::InboxItem`, `analysis::layering::Dep`. `indexer::facts` (`Language`,
   `Reason`, `Fqn`) is the code graph's model but lives inside the indexer. Also `tasks::schedule::Schedule`,
   `prompt_classify::TurnIntent` and the constant `executor::WATCHDOG_ABANDONED`. The store must name them, so it
   reaches up.
2. **Shared utilities live in the API.** `api::util::json_uuid` alone is 27 of the 43 `tasks → api` references and 3
   of the 4 `db → api` ones.
3. **Pure helpers live in task handlers.** All 10 `indexer → tasks` references are file and git utilities
   (`helpers::hash_file`, `file_mtime_ms`, `classify_unscannable`, `scan_logic::is_excluded`, `scan::read_git_remotes`,
   `libraries::resolve_local_target`) that happen to sit in `tasks::handlers`.
4. **Workers carry the API's application state.** `TaskContext` holds `api::state::AppState`, so `tasks` depends on
   `api::events`, `api::stream::StreamHub`, `api::diagram_cache::DiagramCache` and `api::handlers::auth`. The
   composition root and the event types sit inside the API layer, so every worker points up at it.
5. **Domain logic inside the data layer.** `db` calls `assistants::catalogue::assemble_catalogue`,
   `collective::inbox::order_and_filter`, `sdlc::classify`, `libraries::version::parse_semver`,
   `indexer::lang::rust::receiver` and `indexer::resolve::stated_return_type`. The store computes as well as stores.

### What should be done

Each step is mechanical, independently shippable, and removes a measured block of upward references. Order matters:
1 makes the rest enforceable, and 2–3 empty the type and utility imports that every later move would otherwise have to
carry.

| # | Change | Removes |
|---|---|---|
| 1 | **Declare the layering and guard it.** A layer map for `senseid`'s modules in code, plus a test that counts upward `crate::` references in production source and ratchets them (190, down only), in the style of the dangling-reference ratchet. Feed the same map to the Layers diagram so it can show "matches the intended layering" rather than only cycles. | stops new violations |
| 2 | **Move shared utilities to L0.** `api::util` (`json_uuid` and friends) into a bottom `util` module. | ~30 |
| 3 | **Move model types to L0.** A `model` module (or per-domain `model.rs` files at the bottom) for the transcript, catalogue, tracker, inbox, schedule and turn-intent types, the layering `Dep`, and the watchdog constant. Move `indexer::facts` and `indexer::fqn` (the code-graph model) out of the indexer into L0. | ~60 |
| 4 | **Move pure file and git helpers out of `tasks::handlers`** into L0 (`fsutil`, the existing `git`) or into `indexer` where only it uses them. | ~25 |
| 5 | **Invert workers → API.** Move event types (`api::events`) to L0. Give `TaskContext` narrow capabilities instead of `AppState`: the store, the queue, the gateway, an event sink and a cache-invalidation hook. `AppState` stays the composition root, built in `main` and passed down as those capabilities. | ~45 |
| 6 | **Take logic out of the data layer.** `db` returns rows; callers in L2 assemble catalogues, filter inboxes, classify and parse. | ~15 |
| 7 | **Re-measure.** Re-run the cycle analysis; the 30-module tangle should break into layers, and the remaining upward references are the deliberate exceptions, each named in the layer map. | — |

| 8 | **Split the big domains into crates**, once 2–6 have removed their cycles: a bottom `sensei-model` crate first (every split needs it), then `sensei-indexer` (with `adapters`), then `transcript`. A crate boundary turns the layering from a ratcheted test into a compile error, and cuts rebuilds. | makes the layering permanent |

### Step 8 in detail: crates

Cargo refuses a dependency cycle between crates, so a module can become a crate only when nothing it uses points back at
it. Measured on 2026-12-01 (production references):

| Module | Lines | Uses | Used by | Cycles blocking a crate |
|---|---|---|---|---|
| `indexer` | 65,799 | `db` 18, `ir` 11, `tasks` 10, `adapters` 7 | `tasks` 64, `adapters` 13, `db` 9, `api` 5 | `db` ↔ `indexer`, `tasks` ↔ `indexer`, `adapters` ↔ `indexer` |
| `transcript` | 8,908 | `db` 15, `tasks` 9, `paths` 5 | `db` 9, `tasks` 7, `api` 6 | `db` ↔ `transcript`, `tasks` ↔ `transcript` |
| `assistants` | 4,838 | `db` 6, `paths` 4, `api` 1 | `api` 27, `db` 12 | `db` ↔ `assistants` |

What has to happen first, by module:

- **`indexer`.**
  - Steps 3 and 6 remove `db → indexer`: the code-graph model moves to L0, and the store stops calling the indexer's
    resolvers.
  - Step 4 removes `indexer → tasks`.
  - `adapters` is half of a two-way pair with the indexer, so it moves into the same crate.
  - **The crate never touches the store** (user, 2026-12-01). It takes data in and returns data. The worker that
    runs it reads its inputs from the database and writes its results back. All of the indexer's store use is in
    five files, about 9k of its 66k lines, and those files are worker code that move to `tasks`:
    - `persist.rs` (3.9k): nodes, edges, call sites;
    - `pipeline.rs` (2.1k): folder, library and manifest upserts;
    - `reconcile.rs` (1.5k): stale-row drops;
    - `ef_core.rs` (0.9k);
    - `community.rs` (0.6k).

    The parsers, resolvers and facts already take no store.
  - **The crate may read the checkout and run compilers.** That is its job: `compiler_session.rs` (2k) spawns `rustc`
    and `tsc`, and the parsers read source files. Only the database is out of bounds.
- **`transcript`.** The same pattern at a smaller size.
- **`assistants`.** Mostly a catalogue that the API reads. Once step 3 moves its types and step 6 moves the assembly,
  little is left that needs a crate. Leave it a module.

The payoff is largest for the indexer. Today it is 66k of `senseid`'s 354k lines (about a fifth) and is rebuilt on
every daemon change. As a crate it is not rebuilt when the rest of the daemon changes, and its tests run without
compiling the daemon. An edit inside it still rebuilds `senseid` above it. The cost is moving the five store files
into the worker layer, so that each worker reads, calls the crate, and writes.

**Progress (2026-12-02).** `crates/model` (`sensei-model`) holds the model and the pure helpers the indexer reads
source with (`languages`, `classifiers`, `fsutil`, `ir`, `types`, `net::addr`). `crates/indexer` (`sensei-indexer`)
holds `indexer`, `adapters`, `libraries`, the TypeScript driver and the vendored Kotlin and Swift grammars. The store
code moved to the worker as planned (`tasks::code_index`: `persist`, `reconcile`, `pipeline`, `workspace`, `community`,
`ef_core`, and the libraries' writes); `ef_core` and `community` moved whole, because `ef_core`'s derivation reads
`persist`'s row types and both are passes over the stored graph. What the indexer itself used stayed in it: `TellFile`
(filled from the store by `pipeline::shared_world`) and the manifest climb (`placement_on_disk`). Module cycles: 2 → 1
(`tasks`/`watcher`). `crates/transcript` (`sensei-transcript`) holds the assistant transcript parsers and their
fixtures, out of the model; the daemon's `transcript` module keeps the ingest that writes their output.

**Step 9 (2026-12-02): the store and the engine are crates.** `crates/relay` (`sensei-relay`) is the relay core.
`crates/store` (`sensei-store`) is the data layer: every query, naming nothing above it; the store tests that drive
the daemon live in `senseid::store_tests`. `crates/engine` (`sensei-engine`) is everything below the HTTP API: the
domain services, the workers, the gateway setup (`gateway_setup`, out of `api`) and the pure modules they share,
with the layer guard (`architecture`). `senseid` is the shell: `api`, `main.rs` and the daemon-level tests
(`shell_tests::the_shell_is_the_api_and_the_entry_point`). Fixtures the shell's tests share sit behind each crate's
`test-support` feature.

**Separate repositories, later.** A pure indexer core (and a pure assistant core) can live in its own repository, as
the gateway does. Move it only once its interface stops changing weekly. Until then, the ratchets and most indexer fixes
touch both sides, and two repositories would turn each fix into two pull requests and a version bump.

**Per-language crates, after that.** `indexer/lang` is 31k lines over 12 languages: Rust 7.1k, JavaScript and TypeScript
5.6k, then 1.3k–2.7k each. Once an indexer core crate exists, a language can be peeled into its own crate behind the
core's language trait. Then `cargo test -p` on that language compiles the core and that language only. Language work is
where most indexer iteration happens (the per-language resolvers and the ratchets), so that is the win.

- Peel Rust first, then the JS family (`javascript`, `ts_compiler`, `svelte`, `vue` as one crate, since they share a
  compiler).
- Measure the edit-test loop before and after. Peel the rest only if Rust's measured loop is clearly shorter.

**Assistants stay modules.** `assistants` is 4.8k lines in total (`claude_code` 1.4k, `muse` 0.5k) behind an existing
trait. A crate per assistant saves no measurable build time and adds a manifest per adapter. Revisit when one adapter
brings a heavy dependency of its own, which is the case where a crate (or a cargo feature) pays.

Steps 2–4 are pure moves, re-exported for one release so callers can follow, the same way the `relay.rs` split was
done. Step 5 is the only design change; it is also the one that matters most for testability, since a worker built on
narrow capabilities can be tested without a daemon.

## Caveats

- The source graph counts **references**, not calls; a type named in a signature counts as much as a call. That is
  the right measure for layering (a type import is a dependency), not for coupling strength.
- The layer assignment of modules was made from each module's own doc line; a few in L2 could argue for L0 or L3.
  Step 1 makes the assignment explicit and reviewable rather than implied.
- Only `senseid` was analysed at source level. The app and dōjō packages appear in the zones above; their layering is
  the same exercise with TypeScript imports.
