## sensei-core — the core (FSL-1.1-ALv2): model, indexer, transcript, store, engine,
## foundation, logger, dojo-protocol, transcript-formats; the schema (database/);
## the docs and specs.
##
## Consumers (sensei, the dōjō) pin it by tag: `core-vX.Y.Z`. `make release-core`
## cuts one. `make ci` runs what CI runs.
##
## Checkouts of sensei and the dōjō beside this one (SENSEI=../sensei, DOJO=../sensei-dojo)
## are read by the checks that compare the core with them: the indexer's front-end
## corpus and the Jira metric labels.

.PHONY: build test test-fast test-crates test-crates-fast test-template test-affected \
        test-db test-db-if-reachable test-db-apply db-backup-essential \
        ci ci-placement-floor release-core setup-hooks update clean clean-cache \
        check-relay-ratchet check-sql-in-layer check-no-fabrication check-doc-links \
        check-ddl-grants check-ddl-comments check-tracker-docs check-jira-fields-script check-leak-guard

SENSEI ?= ../sensei
DOJO ?= ../sensei-dojo

# The indexer's front-end corpus (real SvelteKit apps): sensei's app and the dōjō,
# from the checkouts beside this one. Its tests fail, naming this, without them.
export SENSEI_FRONT_ENDS ?= $(abspath $(SENSEI)/app):$(abspath $(DOJO)/dojo)

build:
	cargo build --workspace

# ── Tests ─────────────────────────────────────────────────────────────────────
# test-fast — no database; the pre-commit hook runs it.
# test      — everything; DB tests clone the lane's template (`make test-template`).

test-fast: check-relay-ratchet check-sql-in-layer check-no-fabrication check-doc-links check-ddl-grants check-ddl-comments check-leak-guard check-tracker-docs check-jira-fields-script test-crates-fast test-db-apply

test: check-sql-in-layer check-no-fabrication check-doc-links check-ddl-grants check-ddl-comments check-leak-guard check-tracker-docs check-jira-fields-script test-crates test-db-if-reachable

test-crates-fast:
	cargo test -p sensei-foundation -p sensei-model -p sensei-transcript

test-crates:
	cargo test --workspace

# What a change can break: the crates a branch touches, their dependents, and the
# cross-crate guards. BASE defaults to origin/develop.
test-affected:
	scripts/test-affected.py $(BASE)

# Relay is an add-on: the lines in the core that still name it only go down.
check-relay-ratchet:
	python3 -I scripts/split/relay_ratchet.py

# Production SQL lives in the store's pg_store/ only.
check-sql-in-layer:
	@scripts/check-sql-in-layer.py

# A failed read surfaces as an error, never a plausible value.
check-no-fabrication:
	@python3 scripts/check-no-fabrication.py --test >/dev/null || python3 scripts/check-no-fabrication.py --test
	@python3 scripts/check-no-fabrication.py

check-doc-links:
	@python3 scripts/check-doc-links.py --test >/dev/null
	@python3 scripts/check-doc-links.py

# Every role the DDL grants to is a role the DDL creates (a missing one aborts a deploy).
check-ddl-grants:
	@python3 scripts/check-grant-targets.py

# Rationale belongs in `comment on` or docs/database/, not between two columns.
check-ddl-comments:
	@python3 scripts/check-ddl-comments.py

check-tracker-docs:
	@bash scripts/check-tracker-readonly-docs.sh --test >/dev/null || bash scripts/check-tracker-readonly-docs.sh --test
	@bash scripts/check-tracker-readonly-docs.sh

# The tracker_metric enum against the app's labels, in the sensei checkout beside
# this one. Skipped, loudly, without it.
check-jira-fields-script:
	@if [ -d "$(SENSEI)/app" ]; then \
	  SENSEI_APP="$(SENSEI)/app" python3 -I scripts/jira-create-sensei-fields.py --self-test >/dev/null \
	    || SENSEI_APP="$(SENSEI)/app" python3 -I scripts/jira-create-sensei-fields.py --self-test; \
	else \
	  echo "  SKIPPED Jira fields self-test — no sensei checkout at $(SENSEI) (SENSEI=<path>)"; \
	fi

check-leak-guard:
	@bash .githooks/check-no-leaks.sh --test >/dev/null || bash .githooks/check-no-leaks.sh --test

# The template every Rust DB test clones: one per lane (`sensei_test_<lane>`),
# deployed as CI provisions it and stamped with the DDL fingerprint the suite checks.
TEST_TEMPLATE_URL ?= $(shell scripts/lane-db-url.sh 2>/dev/null)
TEST_TEMPLATE_DB = $(lastword $(subst /, ,$(TEST_TEMPLATE_URL)))
test-template:
	dropdb --if-exists --force -h localhost $(TEST_TEMPLATE_DB)
	createdb -h localhost $(TEST_TEMPLATE_DB)
	cd database && DATABASE_URL=$(TEST_TEMPLATE_URL) dbd deploy --scope default
	psql $(TEST_TEMPLATE_URL) -qc "TRUNCATE staging.assistant_events, activity.assistant_events CASCADE"
	psql $(TEST_TEMPLATE_URL) -qc "VACUUM FULL"
	scripts/test-template-fingerprint.sh --stamp $(TEST_TEMPLATE_URL)

# SQL assertions against a real Postgres (RLS, constraints, grants).
test-db:
	./database/tests/run.sh

# The same, skipped loudly when no database is reachable (exit 69) or there is no
# psql (127); any other failure fails.
test-db-if-reachable:
	@./database/tests/run.sh; s=$$?; \
	if [ $$s -eq 69 ] || [ $$s -eq 127 ]; then \
		echo "  SKIPPED SQL tests — no reachable database (run 'supabase start', then 'make test-db')"; \
	elif [ $$s -ne 0 ]; then \
		exit $$s; \
	fi

test-db-apply:
	@./database/tests/self-test-apply.sh; s=$$?; \
	if [ $$s -eq 69 ] || [ $$s -eq 127 ]; then \
		echo "  SKIPPED run.sh --apply self-test — no reachable database"; \
	elif [ $$s -ne 0 ]; then \
		exit $$s; \
	fi
	@./scripts/self-test-lane-db-url.sh; s=$$?; \
	if [ $$s -eq 127 ]; then \
		echo "  SKIPPED lane-db-url self-test — no git"; \
	elif [ $$s -ne 0 ]; then \
		exit $$s; \
	fi

# The data nothing can rebuild (captured activity, learned rules), as JSONL under
# database/backup/essential/. A sensei install runs this before it upgrades.
db-backup-essential:
	@./scripts/db-backup-essential.sh

# ── CI (local; the core has no hosted CI) ─────────────────────────────────────

ci:  ## fmt, clippy, every gate and test, the SQL plan check
	cargo fmt --all --check
	cargo clippy --workspace --all-targets -- -D warnings
	$(MAKE) test
	scripts/check-sql-against-schema.py --database "$(TEST_TEMPLATE_URL)"

# The placement floor against the real engines (rust-analyzer, tsc): minutes.
ci-placement-floor:
	cd crates/indexer/ts-driver && bun install --frozen-lockfile
	cargo test -p sensei-indexer --lib placement_never_falls_below_the_floor -- --ignored --nocapture

# ── Release ───────────────────────────────────────────────────────────────────
# make release-core v=X.Y.Z — on a clean develop: stamps the crates' version,
# snapshots the schema once the project is released, commits, tags core-vX.Y.Z,
# pushes both. Consumers move by changing the tag they pin.

release-core:
	@if [ -z "$(v)" ]; then echo "Usage: make release-core v=X.Y.Z"; exit 1; fi
	@git diff --quiet HEAD || { echo "release-core: refusing — uncommitted changes"; exit 1; }
	@if git tag -l "core-v$(v)" | grep -q .; then echo "release-core: core-v$(v) exists"; exit 1; fi
	@for f in crates/*/Cargo.toml tools/*/Cargo.toml; do \
	  sed -i '' "s/^version = \"[^\"]*\"/version = \"$(v)\"/" "$$f"; \
	done
	@cargo check --workspace --quiet
	@if grep -qE '^[[:space:]]*released:[[:space:]]*true' database/design.yaml; then \
	  (cd database && dbd snapshot --name "core-v$(v)") && git add database/design.yaml database/snapshots; \
	fi
	@git add Cargo.lock crates/*/Cargo.toml tools/*/Cargo.toml
	@git commit -m "chore: core v$(v)"
	@git tag core-v$(v)
	@git push origin HEAD core-v$(v)
	@echo "core-v$(v) pushed. Consumers: point their sensei-core tag at it."

# ── Hooks / dependencies / clean ──────────────────────────────────────────────

setup-hooks:
	git config core.hooksPath .githooks
	chmod +x .githooks/pre-commit
	@echo "Git hooks installed — pre-commit runs make test-fast"

update:
	cargo update
	$(MAKE) test

# target/ may be a symlink to a separate build volume. Plain `cargo clean` deletes
# the link, leaving the folder it names full and sending the next build back to the
# main disk, so clean that folder instead, then put it back empty (cargo removes it,
# and a build through a dangling link fails). A linked folder cargo never built
# into has no CACHEDIR.TAG: nothing to clean, and cargo refuses it.
clean:
	@d=$$(readlink target 2>/dev/null); \
	 if [ -n "$$d" ] && [ ! -f "$$d/CACHEDIR.TAG" ]; then :; \
	 else cargo clean $${d:+--target-dir "$$d"} && { [ -z "$$d" ] || mkdir -p "$$d"; }; fi
	@if [ -d database/backup ]; then find database/backup -name 'backup-*.dump' -mtime +7 -delete -print; fi

clean-cache:
	@inc=target/debug/incremental; \
	if [ -d "$$inc" ]; then \
	  find "$$inc" -mindepth 1 -maxdepth 1 -type d -print0 \
	    | xargs -0 -I{} stat -f "%m %N" "{}" 2>/dev/null \
	    | sort -rn | tail -n +6 | awk '{print $$2}' \
	    | xargs -r -I{} rm -rf "{}"; \
	  echo "  $$inc: kept last 5, rest pruned"; \
	fi
