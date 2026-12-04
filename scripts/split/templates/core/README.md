# sensei-core

The private core of [Sensei](https://github.com/sensei-hq/sensei): the model, the
indexer, the transcript parsers, the store, the engine, the foundation, and the
schema (`database/`, managed with [dbd](https://github.com/sensei-hq/dbd)).
Proprietary — see [LICENSE](LICENSE).

The public `sensei` repository (daemon shell, CLI, MCP server, desktop app) and the
private `dojo` repository use it as a git dependency at a tag (`core-vX.Y.Z`).

## Develop

Prerequisites: Rust stable via rustup (with `rust-analyzer` and `rust-src`), Bun,
PostgreSQL 17 on :5432, dbd 0.27, and — for the dōjō schema — the Supabase CLI and Docker.

```bash
make setup-hooks         # once: the pre-commit hook runs make test-fast
make test-fast           # no database
make test-template       # the lane's test database
make test                # everything
make ci                  # what CI would run: fmt, clippy, make test, the SQL plan check
```

## Release

```bash
make release-core v=0.29.0   # on a clean develop: stamps the crates, commits, tags core-v0.29.0, pushes
```

Then move a consumer's pin: `tag = "core-v0.29.0"` in sensei's `Cargo.toml`,
`CORE_REF` in the dōjō's `deps.env`.

Details: [CLAUDE.md](CLAUDE.md).
