# Full Muse support in sensei — spec (#534, #348)

Muse (Meta's `muse` CLI, verified 1.4.25 at `~/.local/bin/muse`) becomes a
first-class assistant everywhere Claude Code is: daemon detection +
configuration + health, the marketplace plugin ported to Muse's native
format, dōjō surfaces attributing it, and its sessions ingested as
transcripts. No hard-coded assistant list omits it (#534's done-when).

Researched 2026-11-29 (4-track workflow + live format probes); all paths
below were read, and every Muse path/format was verified on this machine.

## Ground truths (established, not assumed)

- **Binary/config**: `muse` on PATH; config root
  `${XDG_CONFIG_HOME:-$HOME/.config}/muse` (`settings.json` with camelCase
  `mcpServers`, `trust.json`, `skills/`). No `paths.base`-style deploy
  variants to care about.
- **Sessions**: `$XDG_DATA_HOME/muse/sessions/YYYY/MM/DD/<uuid>/session.jsonl`
  (flat JSONL records + rare transaction frames + `omitted_record`
  markers). IDs are UUIDs — the same shape as Claude's.
- **Plugin contract** (validator-enforced): `.muse-plugin/plugin.json`,
  `schemaVersion: 1`; capabilities limited to `skills`, `commands`,
  `hooks`, `mcpServers`, `reminders`. `tools`, `agents`, `outputStyles`,
  `settings`, `apps` are **rejected**. IDs `^[a-z0-9][a-z0-9._-]{0,79}$`.
  Hooks are structured argv (`["sh","hooks/x.sh"]`), never shell strings.
  Gates: `muse skills validate` then `muse plugins validate`, both
  `valid:true` with empty diagnostics.
- **Skills interop**: `muse skills import --from claude|codex` exists —
  the 24 skill bodies may import nearly verbatim (frontmatter
  `name`/`description` verified on bundled skills).
- **Catalogue mechanics**: `sensei.assistant_catalogue` seed
  (`database/import/staging/assistant_catalogue.jsonl` + DDL + import
  procedure + words view) owns id/name/kind/aliases/crew/launch.
  `catalogue.rs` today uses `'muse'` as its canonical UNKNOWN example —
  adding the seed row flips it to classified automatically. Terminal
  precedent: codex `{kind: assistant, joins_crew: true, launch_template:
  'cd "{repo}" && codex'}`.
- **Lanes are data-driven**: `packages/state/relay/types.ts`
  (`family: string` + catalogue name/kind) — no lane change needed once
  the seed row exists.
- **Relay runs carry no assistant**: `dojo.relay_sessions` has no
  assistant/model column (mirror of daemon-local runs); the only
  hard-coded Claude surface in prod code is `SPRINT_VALUES`
  (`claude_secs`/`claude_n`) in `server/delivery-ingest.ts`.
  Metrics-by-assistant does not exist anywhere yet.

## Layer A — daemon registry (slice 1 + 3)

- Seed row `{id: 'muse', name: 'Muse', kind: 'assistant', joins_crew:
  true, launch_template: 'cd "{repo}" && muse'}` (verified CLI takes no
  subcommand for interactive start — repo will re-verify at build).
- New `crates/senseid/src/assistants/muse.rs` mirroring
  `claude_code.rs` (rich adapter, not `McpFileAssistant`): `detect()`
  (PATH `muse` + config dir), `configure()` (`muse plugins marketplace
  add` + `plugins install sensei` + manifest verify), `upgrade()`,
  `remove()`, `keep_alive()`, `config_health()`, `find_muse_binary`
  helper. Register in `all_assistants()`; the
  `every_registry_id_resolves_through_the_catalogue_seed` test pins the
  seed row.
- Watchdog: extend `CLAUDE_FAMILY` freshness + `tick_adapter` check ids
  if Muse needs them, else document why not. CLI (`init`, `upgrade`,
  `remove`, `resolve`) is id-driven over daemon routes — no change.
- Done-when: `sensei init` on a Muse-only machine detects, installs,
  and health-checks Muse; `sensei upgrade`/`remove` cover it.

## Layer B — marketplace native port (slice 2)

New `marketplace/plugins/sensei-muse/` (or a Muse manifest beside the
Claude one — build decides; validator forbids mixing): `skills/` ~1:1
(24, via import path where clean), `commands/` ported (25, modulo arg
interpolation — verify `$ARGUMENTS` equivalent at build), `mcpServers`
carrying `sensei-mcp` (the `sensei-mcp.sh` launcher reusable as argv),
`hooks/` argv-ified + event-remapped from the Claude set, `reminders/`
hosting the intake nudge. The 14 `agents/` become commands/skills/MCP
dispatch (no agents slot). `sensei init` project scope writes
`.agents/skills/`, `AGENTS.md`, and project MCP via `muse mcp add`.
- Done-when: both validators clean; install from a local path works;
  `sensei init` wires a repo for Muse end to end.

## Layer C — dōjō attribution (slice 5)

- Run-level assistant: `activity.runs.assistant` stamped at
  `register_plan` (first task agent), published on the wire, mirrored to
  `dojo.relay_sessions.assistant`, selected in COLS, mapped to the row
  and the run-header meta line. Ad-hoc runs stay NULL throughout.
- `SPRINT_VALUES`: investigated, deliberately NOT extended. `claude_secs`
  is the assistant-working half of a family-blind turn-timing split, so
  Muse sessions already flow into it with correct grain under a wrong
  name. Follow-up (needs its own decision): rename to `assistant_secs`
  or split per-family columns — not a silent vocabulary addition.

## Layer D — transcript adapter (slice 4, #348)

New `crates/sensei-model/src/model/transcript/muse.rs` on the `TranscriptAdapter`
seam, behind `transcripts.consent.muse` (`SOURCES` += `("muse",
"Muse")`; the adapters↔SOURCES count test pins registration):

- **Units**: session dirs under `.local/share/muse/sessions`
  (test-root redirectable like every adapter); unit key = session dir,
  stamp = `session.jsonl` mtime, session id = `muse-<uuid>` (prefix —
  UUIDs collide with Claude's shape).
- **Parse** (all verified against a live log): skip transaction frames
  and `omitted_record` markers; turn = run `started` (`prompt` string)
  … `terminal`; assistant prose = `assistant_message_committed.text`;
  tools = `assistant_tool_calls_committed` /
  `tool_result_batch_committed`; tokens = `goal_usage_attribution`;
  model = `run.model.configured` / `session.metadata`; timestamps =
  `recorded_at`; cwd = `route_facts.cwd` / `workspace_root`.
- **Origin**: `user_intent` `semantic_kind.kind == "chat"` + `surface ==
  "main"` is human (all 17 in the sample); anything else is automated
  until a cron/notification sample says otherwise — verify at build.
- **Family enum**: append `'muse'` to `assistant_family.ddl`
  (append-only; the file documents why). Bump the adapter-count assert
  6→7. Fixtures: scrubbed real sample per #348's done-when.
- Done-when: #348's done-when verbatim — turns, tokens, first-try
  figures from Muse sessions in sensei, consent-gated, tested.

## Slice order

1. Daemon seed + registry + launch (detect/configure e2e).
2. Marketplace native port (validators clean, init e2e).
3. Daemon verify/health/keep_alive/upgrade + watchdog + init/remove.
4. Transcript adapter + enum append + scan e2e (#348).
5. Dōjō attribution (SPRINT keys; run column iff decided).

Every slice: Rust `cargo test` for touched crates + `cargo clippy`,
TS gates where touched, zero-errors policy throughout.

## Decisions (reviewed 2026-11-29)

1. **Mods module — rebuild.** relayGate/runDrive/routing/usage are
   rebuilt on Muse hooks/reminders/MCP in slice 2, not dropped.
2. **Run-level attribution — add the column.** Slice 5 adds the
   daemon `activity.runs` + `dojo.relay_sessions` assistant column,
   the `+server.ts` COLS, and the run header display.
3. **Reasoning ingest — raw too.** The adapter ingests both
   `reasoning_summary_*` and raw `reasoning_committed`.
