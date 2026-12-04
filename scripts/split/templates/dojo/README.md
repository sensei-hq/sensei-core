# The dōjō

The Sensei team web app — workspaces, members, rule packs, team metrics — served at
[dojo.sensei-hq.com](https://dojo.sensei-hq.com). SvelteKit + kavach + Supabase,
deployed as a Cloudflare Worker. Private.

## Setup

Prerequisites: [Bun](https://bun.sh), the Supabase CLI and Docker, read access to
`sensei-hq/sensei-core`, and [dbd](https://github.com/sensei-hq/dbd) for schema work.

```bash
make setup-hooks         # once
make install             # sensei's packages/ and the core at the pinned refs, then bun install
make dev                 # local Supabase + the dōjō on http://127.0.0.1:5173
```

`deps.env` pins what the dōjō builds against: `SENSEI_REF` (sensei's `packages/`)
and `CORE_REF` (sensei-core: the schema). To work against local checkouts instead:
`SENSEI_DIR=../sensei CORE_DIR=../sensei-core make deps`.

## Test and release

```bash
make test-fast           # guards + unit suite (the pre-commit hook)
make ci                  # everything, the schema's SQL tests on the local Supabase included
make deploy-prod CONFIRM=dojo-prod DOJO_DATABASE_URL=<pooler :5432> \
  CLOUDFLARE_API_TOKEN=... CLOUDFLARE_ACCOUNT_ID=...
```

`deploy-prod` applies the schema, deploys the Worker, then waits until the live
`/version` reports the deployed commit. Details: [CLAUDE.md](CLAUDE.md).
