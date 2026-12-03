# Private core, public shell (decided 2026-12-01)

The core logic stays private and the shell is public. Public CI is free, so the shell builds and releases there; the
core is built and tested locally.

## Decision

| Repository | Visibility | Holds |
|---|---|---|
| `sensei-core` (today's `sensei`, renamed) | private | the full history; the pure crates (model, indexer, transcript, relay), the store (`sensei-store`: every query, metric SQL included), the domain services and workers (`sensei-engine`), the foundation (`sensei-foundation`) and `logger`, `database/` (the DDL and its seeds), `dojo-protocol`, and dōjō |
| `sensei` (new) | public, fresh history | the shell: `senseid`'s HTTP API and entry point; `cli`, `mcp`, `bootstrap` (the installer); the desktop app; releases; the tap and marketplace mirrors |
| `gateway`, `website`, `marketplace`, `homebrew-tap` | public | unchanged |

- **One private core repo, not one per library.** The libraries share one model, and most changes cross two of them.
  One workspace, one version tag.
- **Dōjō stays in `sensei-core` for now.** It links no workspace packages, but it shares `dojo-protocol` and the
  `dojo`/`relay` schemas. Since 2026-11-01, 44 of its 121 commits (36%) also touched `crates/` or `app/`. It moves to
  its own private repo once `dojo-protocol` is versioned and stable.
- **The crates are pure** (see `docs/analysis/2026-12-01-architecture-zones-and-layers.md`, step 8). They never touch
  the store; the workers read from the database, call the pure crates, and write back.
- **Dependencies run one way: public → core (user, 2026-12-02).** A core crate names no public one
  (`architecture::the_core_names_nothing_public`). The core crates once used `sensei-bootstrap` for config, paths, the
  schema deploy and the toggle manifest, and the engine used `sensei-logger`; with both public, each repo would have
  needed the other, and a release would have needed a tag in each, each pointing at the other. So the part of
  bootstrap below the installer is `sensei-foundation`, a core crate: config and paths, process utilities, the embedded
  schema and its deploy, the signed toggle manifest, host detection and the compiler engines. `bootstrap` keeps the
  installer (health checks and resolvers, hardware, models, service, tracing, upgrade) and stands on the foundation.
  `logger` is core for the same reason.
- **The DDL is core, with the store (user, 2026-12-02; replaces "the DDL is public").** The store's queries and the
  schema change in the same commit, and the store's tests run against a database dbd deploys from it; with the DDL
  public, every schema change would have been a public commit plus a core commit pinned to it. The foundation embeds
  `database/` to deploy it, so it would have pulled the public repo back into the core too. The schema still ships in
  every binary.
- **The store and the workers are core too (user, 2026-12-02).** The store is a data layer independent of the other
  libraries; the daemon and its workers use it, and the app talks only to the daemon. So everything below the API is
  private: the pure crates, the store, the domain services and the workers. The public shell is the HTTP API and the
  entry point (about 49k of `senseid`'s 270k lines), plus the processes that reach the daemon over HTTP. No module
  below the API references it (`architecture::upward_references_only_go_down`), so the line is clean by construction.

## Why fresh history for the public repo

- Today's repository has been public at times, and every flip exposed its whole history. Splitting code out now does
  not retract that.
- A new public repository starts clean.
- A fresh history also leaves out authors and paths that should not be public.

## Constraints the move must satisfy

1. **Releases publish from the public `sensei`.** Homebrew and the plugin marketplace fetch release binaries
   anonymously, which a private repository's assets do not allow.
2. **Public CI fetches the core with a read-only deploy key** stored as an Actions secret. The shell names the core
   crates as git dependencies at a core tag (`core-vX.Y.Z`); a developer with a `sensei-core` checkout overrides them
   with a local, gitignored `[patch]`. Fork pull requests get no secrets, so they cannot build the shell. That is
   intended. A release tags `sensei-core`, moves the shell's pin to that tag, then tags `sensei`.
3. **No private code reaches public CI output:**
   - the build cache excludes compiled core crates, because a fork PR can restore the base branch's cache;
   - coverage runs on shell crates only;
   - logs are public.
4. **The rename breaks redirects once the new `sensei` exists.** At the switch:
   - re-publish the current release (or repoint the tap formulas and marketplace at the new repository);
   - update every `git` remote;
   - update the workflow references.
5. **Private CI needs working billing.** Otherwise core tests, `dojo-db.yml` and the `dojo-prod` deploy run locally
   through make targets.
6. **Licences:** the shell stays MIT; the core gets a proprietary licence.

## Order

| # | Step | Reversible |
|---|---|---|
| 1 | Layering steps 2–6 remove the module cycles (`architecture::LAYERS` guards them) | yes |
| 2 | Step 8: the pure crates split out inside this workspace | yes |
| 2b | Step 9: the store (`sensei-store`), then the domain services and workers (`sensei-engine`); `senseid` keeps the API and entry point — **done 2026-12-02** | yes |
| 3 | Make targets for local core CI and the dōjō deploys — **done**: `ci-core`, `ci-placement-floor`, `ci-dojo-db`, `dojo-deploy-prod`, `test-affected` | yes |
| 4 | Rename `sensei` → `sensei-core` (private) — **done 2026-12-02**; the public `sensei` created private, `pavan-katakam` maintain | **ask first** |
| 4b | `sensei-foundation` out of bootstrap, `logger` and `database/` core: the core names nothing public | yes |
| 5 | Fill the public `sensei`: the shell with fresh history, the core as a tagged git dependency, hardened CI, releases, and the tap repointed | **ask first** |
| 6 | Later: dōjō to its own private repository | **ask first** |

## Interim

`sensei-hq/sensei-core` is private for good. The new `sensei-hq/sensei` stays **private** until its exact file list has
been reviewed; the first public push cannot be taken back.
