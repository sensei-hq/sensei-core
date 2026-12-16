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
  ("X has no callers") is trusted from the graph only for a language that passes
  B1, B2 and B8 of the common bar (`quality/bar.rs`; the measured rows live in
  `src/quality/bar-report.json` — read the language's row before trusting it).
  For a language below the bar, answer with ripgrep (`--no-ignore -g '!target'`),
  said aloud.
- TDD — a failing test first; zero-errors-policy before starting.
- Work on `develop`.

## Hard rules — never break without explicit user approval

**Don't repeat yourself (DRY). Reuse over duplication.**
Before writing any function, type, constant, or list: search the codebase for an existing implementation. If one exists in a shared crate or module, use it. Never duplicate logic that is already owned by a shared location. Three near-identical lines are a sign to refactor — not a reason to add a fourth.

**No intentional avoidance of shared code.**
If you think a shared crate, function, or pattern should not be used in a given place, stop and ask the user before writing code that works around it. Never document avoidance inline in source code comments (e.g. `// does not depend on X to avoid Y`, `// keep in sync with Z`). If the user approves an avoidance, record the decision in an issue or an ADR, not in a code comment.

**No silent workarounds for architectural decisions.**
Every deliberate deviation from the established architecture (e.g. not using `sensei-bootstrap` from a crate that depends on it, duplicating a type that already exists in a shared crate, maintaining a separate hardcoded list that the daemon should own) must be raised with the user and documented before implementation.

**Write modular, reusable, fully testable code.**
Extract shared logic into functions or crates. Prefer pure functions with clear inputs/outputs over side-effecting code. Design for testability: avoid hard-coding paths, environment globals, or network calls that cannot be injected or mocked. If a function cannot be unit-tested, ask whether it should be refactored before writing it.

**Never fabricate data on a failure path. Return an error, not a plausible default.**
When a fallible read/lookup/parse/RPC fails, the service MUST surface the failure — propagate the error (a 4xx/5xx, an `Err`, or an explicit error state the UI renders) — and MUST NOT substitute a fabricated, dummy, placeholder, or fixture value that a caller can't distinguish from a real result. Forbidden on a failure/miss path:
- Minting a synthetic identity (a fake workspace/folder/session id like `format!("p-{name}")`, a made-up uuid, a placeholder record) when a lookup misses. A miss is `None`/404, never an invented row.
- `.unwrap_or_default()` / `.unwrap_or(<value>)` / `.ok()` / `catch { return fixture }` on a fallible DB/network call in a **read handler or loader**, which turns a failure into an empty-or-zero "success" (200 with `[]`/`0`) — indistinguishable from a genuinely-empty result. The daemon idiom is `.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?`; frontends surface an error state.
- Persisting a plausible-but-wrong value (a defaulted family/model/timestamp) when the real one is absent, instead of skipping or erroring.
- Returning a fixture/mock from a shipped code path on error (esp. money-, identity-, or governance-facing screens).
Honest-empty (`None`, `[]`, `0`) is correct ONLY when the data genuinely is empty — never as a mask for a failure. `#[cfg(test)]`/fixtures used *inside tests* are fine; fixtures reachable in production are not. Fail closed on safety/identity. Any deliberate exception must be raised with the user and documented in an issue, never hidden in a fallback.
