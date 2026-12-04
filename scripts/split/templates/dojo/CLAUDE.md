# The dōjō

The team web app: SvelteKit + kavach + Supabase, a Cloudflare Worker at
dojo.sensei-hq.com. App conventions are in [`dojo/CLAUDE.md`](dojo/CLAUDE.md).

## Structure

| Path        | Purpose                                                        |
|-------------|----------------------------------------------------------------|
| `dojo/`     | The app                                                        |
| `supabase/` | The local Supabase stack it develops against                   |
| `deps.env`  | The pinned sensei ref and sensei-core tag                      |
| `packages`  | → `.shell/packages`: sensei's shared code (`make deps`; gitignored) |
| `.core/`    | sensei-core at its tag: the schema (`make deps`; gitignored)  |

Dependencies run one way: the dōjō names sensei (its `packages/`) and the core (its
schema); neither names the dōjō. **The dōjō's schema is the core's** (`database/`
there): a schema change is made in the core, released as a tag, then pinned here in
`deps.env`. `make deploy-prod` applies it from `.core/`.

## Common commands

```bash
make install             # deps (packages + .core) then bun install
SENSEI_DIR=../sensei CORE_DIR=../sensei-core make deps   # link local checkouts instead
make dev                 # Supabase + the dōjō on 127.0.0.1:5173
make test-fast           # guards + unit suite (the pre-commit hook)
make ci                  # + svelte-check + the schema's SQL tests on the local Supabase
make deploy-prod CONFIRM=dojo-prod DOJO_DATABASE_URL=... # schema, then Worker, then verify
```

This repository is private and has no hosted CI: `make ci` is its CI and
`make deploy-prod` its release, run by a person. The Worker never deploys ahead of
its schema.

## Rules

- TDD: a failing test first, then the change, in separate commits.
- `bun run check` 0 errors / 0 warnings before a commit.

@HARD_RULES@
