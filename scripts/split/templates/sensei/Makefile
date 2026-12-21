## Sensei — the public shell: desktop app, daemon shell, CLI, MCP server, plugin.
##
## Components:
##   app/         — Tauri + SvelteKit desktop app
##   crates/      — senseid (daemon shell), cli (`sensei`), mcp, bootstrap
##   packages/    — TypeScript shared by the app and the dōjō
##   marketplace/ — the Claude Code plugin (mirrored to sensei-hq/marketplace)
##   homebrew/    — formula + cask templates (rendered into sensei-hq/homebrew-tap)
##
## The core (sensei-hq/sensei-core, FSL-1.1-ALv2) is a git dependency at one tag; see
## README.md for building against a local core checkout. Targets that need the
## core's files (its schema, its backup script) read them from $(CORE).
##
## Versioning: VERSION is the single source. `make bump v=...` on develop, then
## PR → main, then `make release` on main (it pushes the tag; release.yml builds).

.PHONY: crates crates-debug crates-all fetch-core \
        install install-service install-app install-debug db-backup-essential \
        app-dev app-check app-e2e-build app-e2e-bundle \
        test test-fast test-crates test-crates-fast test-app test-app-unit test-plugin test-template \
        test-app-e2e test-app-e2e-cold _e2e-cold-pre _e2e-cold-post reset-e2e-db \
        setup-hooks update bump ship release tap-push marketplace-push plugin-types \
        clean clean-cache

VERSION := $(shell cat VERSION)
# In-place sed: GNU takes `-i`, BSD (macOS) takes `-i ''`.
SED_I := $(shell sed --version >/dev/null 2>&1 && echo "sed -i" || echo "sed -i ''")

# The core this repository's targets and specs read: `make fetch-core` clones the
# pinned tag into .core, or links a checkout you have (`CORE_DIR=../sensei-core`).
CORE := .core

fetch-core:  ## The core at .core: the pinned tag (needs read access), or CORE_DIR=<checkout> linked
	scripts/fetch-core.sh

# ── Rust crates ───────────────────────────────────────────────────────────────

# Embedded inference (in-process llama.cpp) is built into daemon builds by default:
# it compiles llama.cpp natively and needs cmake + clang. `EMBED=0` opts out.
CRATE_FEATURES := $(if $(filter 0 no off,$(EMBED)),,--features senseid/embedded-llama-cpp)

# llama.cpp's vendored cpp-httplib does not compile against OpenSSL 3.5+; the
# prelude turns its TLS off (see the file). A caller's own toolchain file wins.
export CMAKE_TOOLCHAIN_FILE ?= $(CURDIR)/scripts/llama-cmake-prelude.cmake

crates:
	cargo build --release -p senseid -p sensei-cli -p sensei-mcp $(CRATE_FEATURES)

crates-debug:
	cargo build -p senseid -p sensei-cli -p sensei-mcp $(CRATE_FEATURES)

# Every crate, the Tauri sidecar's own workspace included, and the embedded path.
crates-all:
	cargo build --release --workspace
	cargo build --release --manifest-path app/src-tauri/Cargo.toml
	cargo build --release -p senseid --features senseid/embedded-llama-cpp

# ── Install ───────────────────────────────────────────────────────────────────
# `install` = service binaries overlaid into the brew prefix + the desktop .app.
# Both release installs reclaim target/ afterwards (it reaches tens of GB), so the
# next build is cold.

install: install-service install-app
	@echo "Reclaiming the build tree..."
	@$(MAKE) clean

# The captured activity and learned data nothing can rebuild, exported before an
# install changes the schema. The script is the core's.
db-backup-essential:
	@if [ -x "$(CORE)/scripts/db-backup-essential.sh" ]; then \
	  cd "$(CORE)" && ./scripts/db-backup-essential.sh; \
	else \
	  echo "db-backup-essential: SKIPPED — no core at $(CORE) (make fetch-core)"; \
	fi

# `bin.install` leaves the brew binaries 0555, so they are unlinked, not
# overwritten. brew services stop first: launchd's keep_alive respawns a pkill'd
# daemon within milliseconds. Re-signed so the Tauri sidecar can spawn them.
install-service: db-backup-essential crates
	@if ! brew list --formula sensei >/dev/null 2>&1; then \
	  echo "Cold install: brew install sensei-hq/tap/sensei (one-time)..."; \
	  brew tap sensei-hq/tap https://github.com/sensei-hq/homebrew-tap >/dev/null 2>&1 || true; \
	  brew install sensei-hq/tap/sensei; \
	fi
	@echo "Stopping sensei service (so the new binary actually takes effect)..."
	-@brew services stop sensei >/dev/null 2>&1
	-@pkill -x senseid 2>/dev/null
	@sleep 1
	@DEST=$$(brew --prefix sensei)/bin && \
	rm -f "$$DEST/senseid" "$$DEST/sensei" "$$DEST/sensei-mcp" && \
	cp target/release/senseid    "$$DEST/senseid" && \
	cp target/release/sensei     "$$DEST/sensei" && \
	cp target/release/sensei-mcp "$$DEST/sensei-mcp" && \
	./scripts/codesign-local.sh "$$DEST/senseid" "$$DEST/sensei" "$$DEST/sensei-mcp" && \
	echo "Overlaid fresh release binaries into $$DEST (codesigned)"
	@echo "Restarting sensei service so the new daemon is live..."
	-@brew services start sensei
	@$(MAKE) mcp-refresh-note

# One-time, per machine: a self-signed `sensei-dev` code-signing identity, so
# macOS keeps Keychain "Always Allow" and folder access across rebuilds.
.PHONY: dev-signing-cert
dev-signing-cert:
	@./scripts/create-dev-signing-cert.sh

# Stop a running Sensei.app first: `cp -R` over it mixes old code with new
# resources and the next launch fails its signature check.
install-app: db-backup-essential
	cd app && bunx tauri build
	@if [ -d app/src-tauri/target/release/bundle/macos/Sensei.app ]; then \
	  if pgrep -x sensei-desktop > /dev/null; then \
	    echo "Stopping running Sensei.app (pid $$(pgrep -x sensei-desktop))..."; \
	    osascript -e 'tell application "Sensei" to quit' 2>/dev/null || pkill -x sensei-desktop || true; \
	    sleep 1; \
	  fi; \
	  rm -rf /Applications/Sensei.app; \
	  cp -R app/src-tauri/target/release/bundle/macos/Sensei.app /Applications/; \
	  scripts/codesign-local.sh --keep-identifier /Applications/Sensei.app; \
	  echo "Installed Sensei.app to /Applications/"; \
	else \
	  echo "Warning: app/src-tauri/target/release/bundle/macos/Sensei.app not found — skipping /Applications copy"; \
	fi

# Debug binaries into the brew prefix (no app); reclaims target/ like `install`.
install-debug: db-backup-essential crates-debug
	@echo "Stopping sensei service (so the new binary actually takes effect)..."
	-@brew services stop sensei >/dev/null 2>&1
	-@pkill -x senseid 2>/dev/null
	@sleep 1
	@DEST=$$(brew --prefix sensei)/bin && \
	rm -f "$$DEST/senseid" "$$DEST/sensei" "$$DEST/sensei-mcp" && \
	cp target/debug/senseid    "$$DEST/senseid" && \
	cp target/debug/sensei     "$$DEST/sensei" && \
	cp target/debug/sensei-mcp "$$DEST/sensei-mcp" && \
	./scripts/codesign-local.sh "$$DEST/senseid" "$$DEST/sensei" "$$DEST/sensei-mcp" && \
	echo "Overlaid debug binaries into $$DEST (codesigned)"
	@echo "Restarting sensei service so the new daemon is live..."
	-@brew services start sensei
	@$(MAKE) mcp-refresh-note
	@echo "Reclaiming the build tree..."
	@$(MAKE) clean

# The MCP server is a thin stdio proxy to :7744 with a static tool list, so a
# daemon-only upgrade is live at once; a tool-surface change needs the plugin
# refreshed.
.PHONY: mcp-refresh-note
mcp-refresh-note:
	-@"$$(brew --prefix sensei)/bin/sensei" upgrade >/dev/null 2>&1 \
	  && echo "  ✓ ran 'sensei upgrade' — assistant plugins refreshed" || true
	@echo ""
	@echo "  ℹ  Daemon-only upgrades are LIVE IMMEDIATELY — the sensei MCP is a thin"
	@echo "     proxy to :7744, so a running session keeps working, no reconnect needed."
	@echo "     Only if the MCP TOOL SURFACE or plugin hooks changed, refresh the plugin:"
	@echo "       claude plugin update sensei@sensei-marketplace"
	@echo ""

# ── Desktop app dev / e2e ─────────────────────────────────────────────────────

app-dev:
	cd app && cargo build --manifest-path src-tauri/Cargo.toml && bunx tauri dev

# The debug bundle with the e2e-testing feature (the Playwright IPC socket).
app-e2e-build: install-debug app-e2e-bundle

# The e2e bundle alone, leaving the installed daemon as it is: reinstalling
# senseid changes its cdhash, and the Keychain revokes "Always Allow" with it.
app-e2e-bundle:
	cd app && bunx tauri build --debug --features e2e-testing
	scripts/codesign-local.sh app/src-tauri/target/debug/bundle/macos/Sensei.app

# Type-check SvelteKit sources (~30s, so in `test`, not the pre-commit `test-fast`).
app-check:
	cd app && bun run check

# ── Tests ─────────────────────────────────────────────────────────────────────
# test-fast — no database; the pre-commit hook runs it.
# test      — everything; the crates' DB tests clone the lane's template database
#             (`make test-template` builds it from the core's schema).

test-fast: check-no-fabrication check-doc-links check-brew-tokens check-tap-render check-leak-guard test-crates-fast test-app-unit test-plugin

test: check-no-fabrication check-doc-links check-brew-tokens check-tap-render check-leak-guard test-crates app-check test-app-unit test-plugin

test-crates-fast:
	cargo test -p sensei-bootstrap

test-crates:
	cargo test --workspace

test-app: test-app-unit

test-app-unit:
	cd app && bun run test:unit

# A failed read surfaces as an error, never a plausible value: a ratchet over
# failure-mask shapes (scripts/fabrication-baseline.json only goes down).
.PHONY: check-no-fabrication check-doc-links check-brew-tokens check-tap-render check-leak-guard
check-no-fabrication:
	@python3 scripts/check-no-fabrication.py --test >/dev/null || python3 scripts/check-no-fabrication.py --test
	@python3 scripts/check-no-fabrication.py

# Every relative link in the docs points at a tracked file.
check-doc-links:
	@python3 scripts/check-doc-links.py --test >/dev/null
	@python3 scripts/check-doc-links.py

# README's brew tokens name the formula and cask homebrew/ defines.
check-brew-tokens:
	@python3 scripts/check-brew-tokens.py

# The tap renderer refuses a formula or cask nobody outside the org can install.
check-tap-render:
	@python3 -I scripts/render-homebrew-tap.py --self-test >/dev/null 2>&1 || python3 -I scripts/render-homebrew-tap.py --self-test

check-leak-guard:
	@bash .githooks/check-no-leaks.sh --test >/dev/null || bash .githooks/check-no-leaks.sh --test

# The plugin validated the way Claude Code reads it, then its tests. Skipped,
# loudly, without the `claude` (or `muse`) CLI.
SENSEI_PLUGIN := marketplace/plugins/sensei
SENSEI_MUSE_PLUGIN := marketplace/plugins/sensei-muse
test-plugin:
	@if ! command -v claude >/dev/null 2>&1; then \
		echo "  SKIPPED plugin tests — no claude CLI on PATH"; \
	else \
		claude plugin validate $(SENSEI_PLUGIN) && claude plugin test $(SENSEI_PLUGIN); \
	fi
	@if ! command -v muse >/dev/null 2>&1; then \
		echo "  SKIPPED muse plugin tests — no muse CLI on PATH"; \
	else \
		muse plugins validate $(SENSEI_MUSE_PLUGIN) --json | grep -q '"valid": *true' && bash $(SENSEI_MUSE_PLUGIN)/hooks/test-hooks.sh; \
	fi

# The template every Rust DB test clones: one per lane (`sensei_test_<lane>`),
# deployed from the core's schema and stamped with its fingerprint, which the
# suite checks before its first clone. Rebuild after the core tag moves.
TEST_TEMPLATE_URL ?= $(shell $(CORE)/scripts/lane-db-url.sh 2>/dev/null)
TEST_TEMPLATE_DB = $(lastword $(subst /, ,$(TEST_TEMPLATE_URL)))
test-template:
	@test -d "$(CORE)/database" || { echo "test-template: no core schema at $(CORE)/database (make fetch-core)"; exit 1; }
	dropdb --if-exists --force -h localhost $(TEST_TEMPLATE_DB)
	createdb -h localhost $(TEST_TEMPLATE_DB)
	cd "$(CORE)/database" && DATABASE_URL=$(TEST_TEMPLATE_URL) dbd deploy --scope default
	psql $(TEST_TEMPLATE_URL) -qc "TRUNCATE staging.assistant_events, activity.assistant_events CASCADE"
	psql $(TEST_TEMPLATE_URL) -qc "VACUUM FULL"
	"$(CORE)/scripts/test-template-fingerprint.sh" --stamp $(TEST_TEMPLATE_URL)

# E2E runs against the throwaway `sensei_e2e` database; the real `sensei` one is
# never touched.
reset-e2e-db:
	@echo "[e2e] Dropping sensei_e2e for a clean slate..."
	dropdb --if-exists sensei_e2e

# reset=false keeps the existing e2e database. The trap restores the real daemon
# if Playwright is killed before its teardown runs.
reset ?= true
test-app-e2e: app-e2e-build
	$(if $(filter true,$(reset)),$(MAKE) reset-e2e-db)
	cd app && trap 'pkill -f "instance e2e" 2>/dev/null; brew services start sensei >/dev/null 2>&1 || true' EXIT INT TERM; bun run test:e2e

# Cold start: the health page resolves postgres, ollama and the daemon itself.
# The service name is the unversioned formula (latest major), matching the
# bootstrap resolver's fresh-install target — a pinned @<major> here drifts
# whenever Homebrew's latest moves.
_e2e-cold-pre:
	@echo "[e2e-cold] Setup: drop sensei_e2e + stop all three services"
	-brew services start postgresql
	@sleep 2
	-dropdb --if-exists sensei_e2e
	-brew services stop postgresql
	-brew services stop ollama
	-brew services stop sensei
	-pkill -x senseid
	@sleep 1

_e2e-cold-post:
	@echo "[e2e-cold] Teardown: restart services (including user's brew sensei)"
	-brew services start postgresql
	-brew services start ollama
	-brew services start sensei

test-app-e2e-cold: app-e2e-build _e2e-cold-pre
	@cd app && bun run test:e2e:cold ; \
	  RC=$$? ; \
	  cd .. ; \
	  make _e2e-cold-post ; \
	  exit $$RC

# ── Git hooks / dependencies ──────────────────────────────────────────────────

setup-hooks:
	git config core.hooksPath .githooks
	chmod +x .githooks/pre-commit
	@echo "Git hooks installed — pre-commit runs make test-fast"

update:
	cargo update
	cd app && bun update
	$(MAKE) test
	@echo "Review: git diff Cargo.lock app/bun.lock"

# ── Version and release ───────────────────────────────────────────────────────
# make bump v=patch|minor|major|X.Y.Z — on a clean develop: stamps every manifest,
# commits, pushes develop. Then PR → main; on main, `make release` tags and pushes.

ship:
	@if [ -z "$(v)" ]; then echo "Usage: make ship v=patch|minor|major|<version>"; exit 1; fi
	@$(MAKE) bump v=$(v)

bump:
	@if [ -z "$(v)" ]; then echo "Usage: make bump v=patch|minor|major|<version>"; exit 1; fi
	@./scripts/release-guard.sh bump
	$(eval _v := $(shell \
	  cur=$$(cat VERSION); \
	  if [ "$(v)" = "patch" ]; then echo "$$cur" | awk -F. '{printf "%s.%s.%s", $$1, $$2, $$3+1}'; \
	  elif [ "$(v)" = "minor" ]; then echo "$$cur" | awk -F. '{printf "%s.%s.0", $$1, $$2+1}'; \
	  elif [ "$(v)" = "major" ]; then echo "$$cur" | awk -F. '{printf "%s.0.0", $$1+1}'; \
	  else echo "$(v)"; \
	  fi))
	@if git tag -l "v$(_v)" | grep -q .; then \
	  echo "Error: tag v$(_v) already exists. Current VERSION is $$(cat VERSION)."; exit 1; fi
	@cur=$$(cat VERSION); \
	if [ "$$(printf '%s\n%s' "$$cur" "$(_v)" | sort -V | tail -1)" = "$$cur" ]; then \
	  echo "Error: $(_v) is not above the current $$cur"; exit 1; fi
	@echo "Bumping $$(cat VERSION) → $(_v)"
	@echo "$(_v)" > VERSION
	@$(SED_I) 's/"version": "[^"]*"/"version": "$(_v)"/' app/package.json app/src-tauri/tauri.conf.json
	@$(SED_I) "s/^version = \"[^\"]*\"/version = \"$(_v)\"/" app/src-tauri/Cargo.toml
	@for crate in senseid cli mcp bootstrap; do \
	  $(SED_I) "s/^version = \"[^\"]*\"/version = \"$(_v)\"/" "crates/$$crate/Cargo.toml"; \
	done
	@cargo check --workspace --offline --quiet 2>/dev/null || cargo check --workspace --quiet
	@(cd app/src-tauri && cargo check --offline --quiet 2>/dev/null || cargo check --quiet)
	@$(SED_I) "s/version \"[^\"]*\"/version \"$(_v)\"/" homebrew/Formula/sensei.rb homebrew/Casks/senseihq.rb
	@$(SED_I) 's/"version": "[^"]*"/"version": "$(_v)"/' marketplace/package.json marketplace/catalog.json \
	  marketplace/.claude-plugin/marketplace.json marketplace/plugins/sensei/.claude-plugin/plugin.json
	@git add VERSION Cargo.lock app/src-tauri/Cargo.lock \
	  app/package.json app/src-tauri/tauri.conf.json app/src-tauri/Cargo.toml \
	  crates/senseid/Cargo.toml crates/cli/Cargo.toml crates/mcp/Cargo.toml crates/bootstrap/Cargo.toml \
	  homebrew/Formula/sensei.rb homebrew/Casks/senseihq.rb \
	  marketplace/package.json marketplace/catalog.json \
	  marketplace/.claude-plugin/marketplace.json marketplace/plugins/sensei/.claude-plugin/plugin.json
	@git commit -m "chore: bump to v$(_v)"
	@git push origin develop
	@echo "v$(_v) is bumped on develop. Next: PR develop → main, merge when green, then on main: make release"

release:
	@./scripts/release-guard.sh release
	$(eval _v := $(shell tr -d '[:space:]' < VERSION))
	@git tag v$(_v)
	@git push origin v$(_v)
	@echo "Pushed v$(_v) — release.yml builds the artifacts, the release and the tap."
	@$(MAKE) marketplace-push
	@$(MAKE) install
	@git checkout -q develop && git pull -q --ff-only origin develop && \
	  git merge --no-ff -q main -m "Merge main (v$(_v)) into develop" && \
	  git push -q origin develop && echo "develop now carries main (v$(_v))"

# Manual escape hatch for a formula/cask body change outside a release. Refuses
# an unrendered template: release.yml's update-tap is the tap's only writer.
tap-push:
	@if grep -q 'REPLACE_WITH_' homebrew/Formula/sensei.rb homebrew/Casks/senseihq.rb; then \
	  echo "refusing to push: homebrew/ still holds REPLACE_WITH_* placeholders (templates)."; \
	  exit 1; \
	fi
	@tmpdir=$$(mktemp -d) && \
	git clone git@github.com:sensei-hq/homebrew-tap.git "$$tmpdir" 2>&1 && \
	cp homebrew/Formula/sensei.rb "$$tmpdir/Formula/" && \
	cp homebrew/Casks/senseihq.rb "$$tmpdir/Casks/" && \
	cd "$$tmpdir" && git add -A && \
	git diff --cached --quiet && echo "homebrew-tap already up to date" || \
	  (git commit -m "chore: sync from sensei" && git push origin main) && \
	rm -rf "$$tmpdir"

# The plugin's hook types come from the file Claude Code writes beside a loaded mod:
#   make plugin-types src=<path to claude-code .d.ts>
plugin-types:
	@if [ -z "$(src)" ]; then echo "Usage: make plugin-types src=<engine-written claude-code .d.ts>"; exit 1; fi
	@head -1 "$(src)" | grep -q '^// Written by Claude Code ' || { echo "Error: $(src) is not a file Claude Code wrote"; exit 1; }
	@cp "$(src)" marketplace/plugins/sensei/.claude-plugin/types/claude-code/index.d.ts
	@app/node_modules/.bin/tsc -p marketplace

marketplace-push:
	@tmpdir=$$(mktemp -d) && \
	git clone git@github.com:sensei-hq/marketplace.git "$$tmpdir" 2>&1 && \
	rsync -a --delete --exclude='.git' marketplace/ "$$tmpdir/" && \
	cd "$$tmpdir" && git add -A && \
	git diff --cached --quiet && echo "marketplace already up to date" || \
	  (git commit -m "chore: sync from sensei" && git push origin main) && \
	rm -rf "$$tmpdir"

# ── Clean ─────────────────────────────────────────────────────────────────────
# clean       — target/ (both workspaces) and the app's build output.
# clean-cache — prune rustc incremental caches, keeping the 5 newest per crate.

clean:
	cargo clean
	@if [ -d app/src-tauri/target ]; then (cd app/src-tauri && cargo clean); fi
	rm -rf app/.svelte-kit app/build

clean-cache:
	@for base in target app/src-tauri/target; do \
	  inc="$$base/debug/incremental"; \
	  if [ ! -d "$$inc" ]; then continue; fi; \
	  find "$$inc" -mindepth 1 -maxdepth 1 -type d -print0 \
	    | xargs -0 -I{} stat -f "%m %N" "{}" 2>/dev/null \
	    | sort -rn | tail -n +6 | awk '{print $$2}' \
	    | xargs -r -I{} rm -rf "{}"; \
	  echo "  $$inc: kept last 5, rest pruned"; \
	done
