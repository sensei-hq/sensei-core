<!-- OPENSPEC:START -->
# OpenSpec Instructions

These instructions are for AI assistants working in this project.

Always open `@/openspec/AGENTS.md` when the request:
- Mentions planning or proposals (words like proposal, spec, change, plan)
- Introduces new capabilities, breaking changes, architecture shifts, or big performance/security work
- Sounds ambiguous and you need the authoritative spec before coding

Use `@/openspec/AGENTS.md` to learn:
- How to create and apply change proposals
- Spec format and conventions
- Project structure and guidelines

Keep this managed block so 'openspec update' can refresh the instructions.

<!-- OPENSPEC:END -->

# sensei-core — the core (FSL-1.1-ALv2)

## Structure

| Directory      | Purpose                                                              |
|----------------|----------------------------------------------------------------------|
| `crates/`      | The core's crates — one workspace                                    |
| ├ `model`      | `sensei-model`: shared types + pure modules (no DB)                  |
| ├ `indexer`    | `sensei-indexer`: reads a checkout, returns its code graph (no DB)   |
| ├ `transcript` | `sensei-transcript`: each assistant's transcripts → turns (no DB)    |
| ├ `transcript-formats` | The transcript wire formats                                  |
| ├ `store`      | `sensei-store`: every query; names nothing above it                  |
| ├ `engine`     | `sensei-engine`: domain services, workers, gateway setup below the API |
| ├ `foundation` | `sensei-foundation`: config, paths, process utils, the embedded schema + deploy, toggle manifest |
| ├ `logger`     | Structured logging                                                   |
| └ `dojo-protocol` | The daemon ↔ dōjō wire types                                      |
| `database/`    | The schema (dbd): the daemon's and the dōjō's. Files are the source of truth |
| `docs/`        | Product, architecture, design, decisions, backlog — start at `docs/README.md` |
| `openspec/`    | Spec-first change proposals                                          |
| `tools/`       | Stand-alone tools (`session-report`)                                 |
| `scripts/`     | Guards, DB tooling, the split tooling (`scripts/split/`)            |

**Consumers** pin the core by tag (`core-vX.Y.Z`) as a git dependency:
- `sensei-hq/sensei` (public): the daemon's shell (`senseid`), CLI, MCP server, desktop app, plugin.
- `sensei-hq/dojo` (private): the team web app; it deploys the dōjō schema from here.
- `sensei-hq/relay` (private): the relay add-on.

Dependencies run one way: relay → dōjō → sensei → core. **Nothing here names a
consumer**: no path into their trees, no crate of theirs — this checkout builds and
tests alone.

## Common commands

```bash
make build               # cargo build --workspace
make test-fast           # no database (the pre-commit hook)
make test-template       # the lane's test database
make test                # everything
make test-affected       # what a branch can break (before a push)
make ci                  # fmt, clippy, make test, the SQL plan check (the core's CI; no hosted CI)
make ci-dojo-db          # the dōjō schema on local Supabase + its SQL tests
make release-core v=X.Y.Z  # stamp, commit, tag core-vX.Y.Z, push
```

A consumer picks up a core change once it is tagged and its pin moves. While
developing both, a consumer overrides the pin with a `[patch]` in a parent
directory's `.cargo/config.toml` (see sensei's README).

## Database

`database/` holds the DDL (dbd). The daemon embeds it (`foundation`'s schema
module) and deploys it on a version change. For iterating on DDL against a running
daemon, set `SENSEI_DDL_DIR=/abs/path/to/database`.

## Rules

- Always start with `docs/backlog.md`.
- Code navigation: prefer the sensei MCP tools (`search`, `get_callers`/`get_callees`,
  `get_patterns`, `get_rules`, `get_workspace_conventions`) over grep. Reachability
  ("X has no callers") is trusted from the graph only for Rust; other languages answer
  with ripgrep (`--no-ignore -g '!target'`), said aloud.
- TDD — a failing test first; zero-errors-policy before starting.
- Work on `develop`.

@HARD_RULES@
