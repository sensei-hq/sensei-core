# sensei — the public shell

## Structure

| Directory      | Language          | Purpose                                              |
|----------------|-------------------|------------------------------------------------------|
| `app/`         | SvelteKit + Tauri | Desktop app (UI + native shell; its own Cargo workspace in `app/src-tauri`) |
| `crates/`      | Rust              | One workspace of the shell's crates                  |
| ├ `senseid`    |                   | The daemon: HTTP API + entry point                   |
| ├ `cli`        |                   | The `sensei` CLI                                     |
| ├ `mcp`        |                   | The MCP server (a stdio proxy to the daemon)         |
| └ `bootstrap`  |                   | Installer / prerequisite checks                      |
| `packages/`    | TypeScript/Svelte | Shared with the dōjō: `state`, `ui`, `codemap`, `glyphs`, `sdlc-figures`, `testing` |
| `marketplace/` | JSON/Markdown     | The Claude Code plugin (mirrored to sensei-hq/marketplace) |
| `homebrew/`    | Ruby              | Formula + cask TEMPLATES (rendered by release.yml's `update-tap`) |

**The core** (`sensei-hq/sensei-core`, private) — model, indexer, transcript, store,
engine, foundation, logger, dojo-protocol and the schema — is a git dependency pinned
at one tag in `Cargo.toml` (`tag = "core-v…"`). Dependencies run one way: the shell
names the core, never the reverse. A change the core needs is made there, released
as a new tag (`make release-core` in the core), then pinned here.

- `make fetch-core` puts the pinned core at `.core` (gitignored; `CORE_DIR=<checkout>`
  links a local one instead): its schema for
  `make test-template`, its scripts for `db-backup-essential`, its files for the
  frontends' specs (`packages/testing/core-dir.js`).
- Working on both at once: a `[patch]` in a parent directory's `.cargo/config.toml`
  points the core crates at a local checkout (README, "Working on the core").
- Cargo fetches the core over SSH: `CARGO_NET_GIT_FETCH_WITH_CLI=true`.

## Common commands

```bash
make crates              # release build of senseid + sensei + sensei-mcp
make crates-debug        # debug build
make crates-all          # every crate, the Tauri sidecar's workspace included
make install             # service binaries into the brew prefix + the desktop .app
make install-service     # the service binaries only
make app-dev             # tauri dev with hot reload
make test-fast           # no database (the pre-commit hook)
make test-template       # the lane's test database, from the core's schema
make test                # everything
make bump v=patch        # on develop; then PR → main; then `make release` on main
```

## Version

`VERSION` is the single source. A release ships from `main` by version tag:
`make bump` on a clean develop, PR to `main`, then `make release` on `main` (tags and
pushes the tag; `release.yml` builds, publishes the release and renders the tap).
`scripts/release-guard.sh` refuses either step anywhere else. The marketplace mirror
is pushed by `make release`, so a plugin version never points at binaries that do
not exist yet.

## Rules

- Code navigation: prefer the sensei MCP tools (`search`, `get_callers`/`get_callees`,
  `get_patterns`, `get_rules`) over grep; fall back to ripgrep when one errors or is
  empty, and say so.
- TDD: a failing test first, then the change, in separate commits.
- Work on `develop`; release from `main`.
- This repository is public. No customer, employer or personal names, paths or data
  in code, fixtures, docs or commit messages; the pre-commit leak guard enforces the
  private denylist.

@HARD_RULES@
