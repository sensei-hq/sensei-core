# Private core, public shell (decided 2026-12-01)

The core logic stays private and the shell is public. Public CI is free, so the shell builds and releases there; the
core is built and tested locally.

## Decision

| Repository | Visibility | Holds |
|---|---|---|
| `sensei-core` (today's `sensei`, renamed) | private | the full history; the pure crates (model, indexer, transcript, relay), the store (`sensei-store`: every query, metric SQL included), the domain services and workers (`sensei-engine`), `dojo-protocol`, and dōjō |
| `sensei` (new) | public, fresh history | the shell: `senseid`'s HTTP API and entry point; `cli`, `mcp`, `bootstrap`, `logger`; the desktop app; `database/` (the DDL); releases; the tap and marketplace mirrors |
| `gateway`, `website`, `marketplace`, `homebrew-tap` | public | unchanged |

- **One private core repo, not one per library.** The libraries share one model, and most changes cross two of them.
  One workspace, one version tag.
- **Dōjō stays in `sensei-core` for now.** It links no workspace packages, but it shares `dojo-protocol` and the
  `dojo`/`relay` schemas. Since 2026-11-01, 44 of its 121 commits (36%) also touched `crates/` or `app/`. It moves to
  its own private repo once `dojo-protocol` is versioned and stable.
- **The crates are pure** (see `docs/analysis/2026-12-01-architecture-zones-and-layers.md`, step 8). They never touch
  the store; the workers read from the database, call the pure crates, and write back.
- **The DDL is public; the queries are private (user, 2026-12-02).** `sensei-bootstrap` compiles every tracked file
  under `database/` into its binary to create the database, and `cli`, `mcp` and the desktop app depend on it. The
  shipped binaries are public downloads, so the schema is published with every release anyway. `database/` therefore
  lives in the public repository; the SQL that reads and writes it stays in the private store (`sensei-store`).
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
2. **Public CI fetches the core with a read-only deploy key** stored as an Actions secret. Fork pull requests get no
   secrets, so they cannot build the shell. That is intended.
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
| 4 | Rename `sensei` → `sensei-core` (private) | **ask first** |
| 5 | Create the public `sensei`: the shell with fresh history, the core as a tagged git dependency, hardened CI, releases, and the tap repointed | **ask first** |
| 6 | Later: dōjō to its own private repository | **ask first** |

## Interim

Until step 5, `sensei-hq/sensei` stays **private**. It goes public only for a CI run that cannot happen any other way,
and back to private when that run ends.
