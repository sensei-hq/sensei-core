## The dōjō — the team web app (SvelteKit + kavach + Supabase), a Cloudflare Worker
## at dojo.sensei-hq.com.
##
##   dojo/      — the app
##   supabase/  — the local Supabase stack it develops against
##
## It builds against two dependencies, pinned in deps.env and placed by
## `make deps`: sensei's packages/ (public) and sensei-core's schema (private,
## in .core/). The dōjō's schema is the core's; its deploy runs from .core/.
##
## This repository is private and has no hosted CI: `make ci` is its CI, and
## `make deploy-prod` is its release, run by a person.

.PHONY: deps install dev supabase-up supabase-down check test test-fast test-e2e ci ci-db \
        check-no-fabrication check-doc-links check-leak-guard check-shared-js-specs \
        bump deploy-prod setup-hooks

CORE := .core
SHELL_DIR := .shell
DOJO_LOCAL_URL ?= postgresql://postgres:postgres@127.0.0.1:54322/postgres

deps:  ## Place sensei's packages/ and the core at the refs deps.env pins
	scripts/fetch-deps.sh

install: deps  ## deps, then the dōjō's own packages
	cd dojo && bun install --frozen-lockfile

# ── Local development ─────────────────────────────────────────────────────────
# Supabase on localhost only (auth + db + studio + inbucket). No real secrets:
# every credential resolves via env(). Studio :54323, inbucket (magic links) :54324.
supabase-up:
	supabase start
supabase-down:
	supabase stop

# The local chain a daemon's dojo_sync talks to: supabase, then the dōjō on
# 127.0.0.1:5173 in the foreground. Refuses a busy :5173 rather than drifting to
# a port the daemon would never dial.
dev:  ## Supabase + the dōjō dev server on 127.0.0.1:5173
	@if lsof -nP -iTCP:5173 -sTCP:LISTEN >/dev/null 2>&1; then \
	  echo "dev: port 5173 is already in use:"; lsof -nP -iTCP:5173 -sTCP:LISTEN; exit 1; fi
	@supabase status >/dev/null 2>&1 || supabase start
	@echo "dev: then Sensei.app → Settings → Dōjō → Connection, sign in to http://127.0.0.1:5173"
	cd dojo && bun run dev

# ── Tests ─────────────────────────────────────────────────────────────────────
# test-fast — no database; the pre-commit hook runs it.
# ci        — everything, the schema's SQL tests against the local Supabase included.

test-fast: check-no-fabrication check-doc-links check-leak-guard check-shared-js-specs test

check:
	cd dojo && bun run check

test:
	cd dojo && bun run test

test-e2e:
	cd dojo && bun run test:e2e

check-no-fabrication:
	@python3 scripts/check-no-fabrication.py --test >/dev/null || python3 scripts/check-no-fabrication.py --test
	@python3 scripts/check-no-fabrication.py

check-doc-links:
	@python3 scripts/check-doc-links.py --test >/dev/null
	@python3 scripts/check-doc-links.py

check-leak-guard:
	@bash .githooks/check-no-leaks.sh --test >/dev/null || bash .githooks/check-no-leaks.sh --test

# One spec per dependency the dōjō and the desktop app both declare; the app's
# manifest is the pinned sensei's.
check-shared-js-specs:
	@python3 scripts/check-shared-js-specs.py --self-test >/dev/null || python3 scripts/check-shared-js-specs.py --self-test
	@python3 scripts/check-shared-js-specs.py --app $(SHELL_DIR)/app/package.json

# The dōjō schema deployed the production way to the LOCAL Supabase, then its
# access-rule tests and the runner's own self-test.
ci-db:
	@supabase status >/dev/null 2>&1 || supabase start
	cd $(CORE)/database && DATABASE_URL="$(DOJO_LOCAL_URL)" ../scripts/deploy-dojo-db.sh
	$(CORE)/database/tests/run.sh dojo
	$(CORE)/database/tests/self-test-apply.sh

ci: test-fast check ci-db  ## Everything: the guards, the unit suite, svelte-check, the schema's SQL tests

# ── Version and release ───────────────────────────────────────────────────────

bump:  ## make bump v=X.Y.Z — the version the dōjō shows (dojo/package.json)
	@if [ -z "$(v)" ]; then echo "Usage: make bump v=X.Y.Z"; exit 1; fi
	@sed -i '' 's/"version": "[^"]*"/"version": "$(v)"/' dojo/package.json
	@git add dojo/package.json && git commit -m "chore: dōjō v$(v)"

# Production: the schema first, then the Worker, then wait until the live
# /version reports this commit. The Worker never runs ahead of its schema.
#
# DOJO_DATABASE_URL must be the Supabase pooler on port 5432 (session mode):
# the direct host is IPv6-only, and transaction pooling (:6543) breaks dbd's
# prepared statements. CLOUDFLARE_API_TOKEN and CLOUDFLARE_ACCOUNT_ID deploy the
# Worker; WORKERS_CI selects the Cloudflare adapter, and wrangler keeps the
# Worker's stored variables.
deploy-prod:  ## Deploy schema + Worker to PRODUCTION (CONFIRM=dojo-prod, DOJO_DATABASE_URL, CLOUDFLARE_*)
	@if [ "$(CONFIRM)" != "dojo-prod" ]; then \
	  echo "deploy-prod: refusing — this writes production. Re-run with CONFIRM=dojo-prod."; exit 1; fi
	@if [ -z "$(DOJO_DATABASE_URL)" ]; then \
	  echo "deploy-prod: refusing — DOJO_DATABASE_URL is not set."; exit 1; fi
	@if [ -z "$$CLOUDFLARE_API_TOKEN" ] || [ -z "$$CLOUDFLARE_ACCOUNT_ID" ]; then \
	  echo "deploy-prod: refusing — CLOUDFLARE_API_TOKEN / CLOUDFLARE_ACCOUNT_ID are not set."; exit 1; fi
	@git diff --quiet HEAD || { echo "deploy-prod: refusing — uncommitted changes would not match the deployed commit."; exit 1; }
	cd $(CORE)/database && DATABASE_URL="$(DOJO_DATABASE_URL)" ../scripts/deploy-dojo-db.sh
	cd dojo && bun install --frozen-lockfile && WORKERS_CI=1 bun run build && bunx wrangler deploy
	@want=$$(git rev-parse --short HEAD); \
	for _ in $$(seq 1 30); do \
	  got=$$(curl -fsS https://dojo.sensei-hq.com/version | sed -n 's/.*"gitSha":"\([^"]*\)".*/\1/p'); \
	  [ "$$got" = "$$want" ] && { echo "dojo.sensei-hq.com serves $$got"; exit 0; }; \
	  sleep 10; \
	done; \
	echo "deploy-prod: dojo.sensei-hq.com serves '$${got:-nothing}', not $$want"; exit 1

setup-hooks:
	git config core.hooksPath .githooks
	@echo "Git hooks installed — pre-commit runs make test-fast"
