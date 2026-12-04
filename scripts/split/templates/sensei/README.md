---
organization: Sensei HQ
workspace: sensei
role: product
tagline: Development intelligence for AI-assisted coding
summary: Sensei watches coding sessions, learns your team's patterns and conventions, and feeds that knowledge back to the AI assistant so it gets things right the first time.
stack: [rust, sveltekit, svelte, tauri, typescript, ruby, markdown]
icon: sensei.svg
---

# Sensei

> Development intelligence for AI-assisted coding.

Sensei watches your coding sessions, learns your team's patterns and conventions, and feeds that knowledge back to your AI assistant — so it gets it right the first time.

## Install (macOS)

```bash
brew tap sensei-hq/tap
brew trust sensei-hq/tap                   # Homebrew 7+ loads a third-party tap only once trusted
brew install sensei-hq/tap/sensei          # CLI + daemon + MCP server
brew install --cask sensei-hq/tap/senseihq # Desktop app
```

Homebrew formulae live in [sensei-hq/homebrew-tap](https://github.com/sensei-hq/homebrew-tap).

## Install (Linux)

The desktop app ships as a `.deb` (Ubuntu 22.04 or newer, x86_64) on each
[release](https://github.com/sensei-hq/sensei-releases/releases). Its first-run health check installs
the rest through Homebrew — PostgreSQL 17 with pgvector, Ollama and the sensei binaries — then
creates the database and starts the daemon. It needs Homebrew itself first:

```bash
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
echo 'eval "$(/home/linuxbrew/.linuxbrew/bin/brew shellenv)"' >> ~/.bashrc && source ~/.bashrc
brew tap sensei-hq/tap && brew trust sensei-hq/tap
sudo apt install ./Sensei_<version>_amd64.deb   # then open Sensei from the app menu
```

Without the desktop app: `brew install sensei-hq/tap/sensei pgvector`, then `sensei start`.

`sensei doctor` checks the install: the database, the daemon, the indexing engines
(rust-analyzer and Node.js; `sensei doctor --fix` installs what is missing).

## Install (Windows)

Windows 10 or 11, x64. These are unsigned test builds. Postgres runs in Docker, and sensei's
hooks run under Git for Windows' `sh`.

1. Install the prerequisites, then start the container engine once (Docker Desktop, or
   `podman machine init` then `podman machine start` for Podman):

   ```powershell
   winget install --id Git.Git -e
   winget install --id Docker.DockerDesktop -e   # or Rancher Desktop, or Podman (RedHat.Podman)
   ```

2. Choose the database credentials. Create `%USERPROFILE%\.sensei\.env` with two lines:

   ```text
   PGUSER=sensei
   PGPASSWORD=<a password you choose>
   ```

   sensei creates its Postgres container with these and connects with them. Nothing is generated
   for you, and environment variables of the same names take precedence over the file.

3. Download `Sensei_<version>_x64-setup.exe` from the
   [release](https://github.com/sensei-hq/sensei/releases) and run it. The installer is not
   signed, so SmartScreen shows "Windows protected your PC": choose **More info**, then
   **Run anyway**. It installs for your user only (no administrator) and puts `sensei`,
   `senseid` and `sensei-mcp` on your `PATH`. Without the desktop app, unzip
   `sensei-windows-x86_64.zip` instead and add its folder to your `PATH`.

4. In a new terminal:

   ```powershell
   sensei doctor --fix   # creates the sensei-pg container, installs Ollama, sets up the database
   sensei start          # starts the daemon now and each time you sign in
   ```

Claude Code has to run on Windows itself, not inside WSL, for sensei's hooks to reach the daemon.

## Repository structure

| Directory | Language | Purpose |
|-----------|----------|---------|
| [`app/`](app/) | SvelteKit + Tauri | The desktop app |
| [`crates/`](crates/) | Rust | `senseid` (the daemon), `cli` (`sensei`), `mcp` (the MCP server), `bootstrap` (installer and prerequisite checks) |
| [`packages/`](packages/) | TypeScript + Svelte | Code the desktop app shares with the team web app: `state`, `ui`, `codemap`, `glyphs`, `sdlc-figures` |
| [`marketplace/`](marketplace/) | JSON, Markdown | The Claude Code plugin: skills, commands, agents and hooks, mirrored to [sensei-hq/marketplace](https://github.com/sensei-hq/marketplace) |
| [`homebrew/`](homebrew/) | Ruby | Formula and cask templates, rendered by each release into the tap |
| [`scripts/`](scripts/) | Shell, Python | Release, install and signing helpers; the guards the pre-commit hook runs |

The daemon's engine — the model, the indexer, the store and the schema — is
[`sensei-core`](https://github.com/sensei-hq/sensei-core), which the crates use as a git
dependency at one tag (`tag = "core-v…"` in [`Cargo.toml`](Cargo.toml)); cargo fetches it
like any other dependency.

## Building from source

Prerequisites: macOS with the Xcode command line tools; Rust stable via rustup;
[Bun](https://bun.sh); PostgreSQL 17 on :5432; [dbd](https://github.com/sensei-hq/dbd)
for the test database; cmake and clang for the embedded inference (`EMBED=0` builds without it).

```bash
make setup-hooks        # once: the pre-commit hook runs make test-fast
make fetch-core         # the core at the pinned tag, at .core (its schema, its scripts)
make crates             # senseid, sensei and sensei-mcp (release)
make install            # over the brew install, plus the desktop app
make app-dev            # the desktop app with hot reload
make test-fast          # no database needed
make test-template      # the test database, from the core's schema
make test               # everything
```

### Working on the core at the same time

Keep a `sensei-core` checkout beside this one and override the pinned tag with a
`[patch]` in a **parent** directory's `.cargo/config.toml`, so nothing in this
repository changes:

```toml
# ../.cargo/config.toml — next to both checkouts
[patch."https://github.com/sensei-hq/sensei-core.git"]
sensei-model = { path = "sensei-core/crates/model" }
sensei-indexer = { path = "sensei-core/crates/indexer" }
sensei-transcript = { path = "sensei-core/crates/transcript" }
sensei-transcript-formats = { path = "sensei-core/crates/transcript-formats" }
sensei-store = { path = "sensei-core/crates/store" }
sensei-engine = { path = "sensei-core/crates/engine" }
sensei-foundation = { path = "sensei-core/crates/foundation" }
sensei-logger = { path = "sensei-core/crates/logger" }
dojo-protocol = { path = "sensei-core/crates/dojo-protocol" }
```

Paths are relative to the directory holding `.cargo/`. Link the same checkout as
`.core`, which the Makefile and the frontends' specs read:
`CORE_DIR=../sensei-core make fetch-core`.

## Version and release

`VERSION` is the single source. A release ships from `main` by version tag:

```bash
make bump v=patch       # on a clean develop: stamps every manifest, commits, pushes develop
# PR develop → main, merged when green; then on main:
make release            # tags main, pushes the tag, syncs the marketplace, merges main back
```

The tag runs `release.yml`: the builds, the GitHub release and the Homebrew tap.

## Licence

[MIT](LICENSE). The core ([sensei-core](https://github.com/sensei-hq/sensei-core)) is
source-available under its own licence, FSL-1.1-ALv2.
