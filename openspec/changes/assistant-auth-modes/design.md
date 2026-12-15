# Design: assistant-auth-modes

User direction (2026-12-15, resumed session): support BOTH
credential flows for assistants — API-key (pay-as-you-go) and
subscription login — including a mixed install where some
assistants/routers use each. Trigger: the user's own Muse
login moved from API-key pay-as-you-go to subscription mode, and
sensei had no way to know, show, or honor that. This change is
about ASSISTANT credentials only. The dōjō persona sign-in
(Supabase/GitHub PKCE, `sensei auth`) and the Postgres login
(foundation `credentials`/`host_login`) are untouched.

## Current state (measured 2026-12-15)

Two assistant surfaces exist, and neither names an auth mode:

- **CLI assistants** (`crates/engine/src/assistants/`):
  `ClaudeCodeAssistant`, `MuseAssistant`, plus file-based MCP
  assistants (Cursor, Zed, VS Code, …). The `Assistant` trait
  (`trait_def.rs`) is detect/configure/remove/status/health —
  sensei wires its MCP integration only. Every `Command::new`
  in the module runs plugin/config management (`claude plugin
  install`, `muse plugins install`); no env is constructed for
  assistant processes beyond a `TZ` pin for `ps`. An
  assistant's login therefore comes from ambient state: the
  CLI's own on-disk login, silently overridden by any provider
  API-key variable in the daemon's environment. A user who
  switched the CLI to subscription billing still bills
  pay-as-you-go if e.g. `ANTHROPIC_API_KEY` is exported — and
  nothing anywhere reports which mode is actually in effect.
- **Gateway routers** (daemon inference:
  `gateway_setup/init.rs`, `gateway_keys`, gateway crate
  `RouterConfig{api_key, api_key_env, url}`): one credential
  kind — an API key. Resolution prefers the literal key
  refreshed from the OS keychain (`com.sensei.gateway.router.
  <id>`, account `"default"`, one slot per router), else the
  named env var. Secrets live only in the OS store; the DB
  holds a `credential_ref` handle. There is no credential-kind
  field, and adapters only know how to send an API key.
- **Cost** (`crates/engine/src/cost.rs`): a single user-supplied
  subscription plan (`cost.subscription`: amount/period/plan,
  e.g. Max 20x $200/mo) allocated per day and per result over a
  trailing window. Metered API pricing is a deliberately
  deferred variant ("a separate variant to add later … the
  consumers don't change"). The cost model already anticipates
  mixed billing; credentials do not.
- **Config homes that already exist:** `gateway.routers`
  carries `authentication_type` (`sensei.auth_type` enum:
  `api_key`, `none`) defaulting to `api_key` — but the config
  loader does not map it today, so the engine ignores it.
  Per-user JSON config lives in `sensei.config` (key-value;
  `cost.subscription` is the precedent). No auth-mode
  transition history exists anywhere: the `history.past_*`
  SCD2 tables cover memories/extensions only.

## Feature shape

- **One concept, two surfaces:** an auth mode —
  `api_key` (default; today's behavior everywhere) or
  `subscription` — recorded per gateway router and per CLI
  assistant. Mixed installs are the normal case, not a special
  one: mode is per-router/per-assistant, never global.
- **Gateway routers:** the existing `authentication_type`
  column is the current-config home — extend `sensei.auth_type`
  with `subscription` (full-file DDL update, applied via
  `dbd`, preceded by a blast-radius pass over the enum's and
  table's consumers; the staging importers included) and map
  the column through the config loader, which ignores it
  today. The kind stays in core: the daemon's keychain
  resolver maps it onto the pinned gateway's existing slots
  (core pins gateway tag v0.7.0, whose `RouterConfig` has no
  kind or bearer field) — a subscription token reaches an
  Anthropic router as `oauth:<token>` (the adapter's marker
  convention: Bearer + the oauth beta header, no `x-api-key`)
  and an OpenAI-compat router as the raw bearer token in the
  literal slot. Adapters with no subscription shape at the
  pin (gemini, nvidia, openrouter, typesafe, bedrock) resolve
  no credential and refuse transitions. Routers with type
  `none` (local) are out of scope: no credential, no
  transitions. (The gateway develop line's dedicated bearer
  slot + bearer-kind Anthropic shape landed separately as
  forward work; a future pin bump can adopt it.) Adapters own the wire
  shape per kind: API key as today; subscription token sent
  as the provider's bearer/OAuth credential. Keychain slots
  split by kind (account = kind); the legacy `"default"`
  account reads as `api_key` so existing keychains keep
  working with no migration.
- **CLI assistants:** the trait gains a configured mode and a
  filesystem-only `auth_health` check (the `config_health`
  contract: pure, no network, no secret values in reports —
  presence and mode only). Adapters detect subscription-login
  state from their own on-disk state (Claude Code and Muse
  first; file-based assistants report their host app's mode
  as detected-or-unknown). The check names a **shadowed
  subscription**: configured/detected subscription login with
  the provider API-key variable present in the daemon
  environment, which silently bills pay-as-you-go.
- **Spawn env (the enforcement point):** a pure function maps
  (assistant, mode, resolved credential) to env edits —
  `subscription`: remove the adapter's provider API-key
  variables so the CLI's own login applies; `api_key`: set
  the variable from keychain/env resolution, and a missing
  credential fails BEFORE spawn with a named remedy. Mode is
  authoritative: no silent fallback across kinds. Applied
  where the daemon spawns assistant processes (runs/relay
  launch paths); plugin-management commands are unaffected.
- **Configuration:** router kind in the `gateway.*` tables
  (existing table-driven precedent). Assistant modes in one
  JSON config key, `assistants.auth_modes` (assistant id →
  mode), mirroring `cost.subscription` / `setup.preferences`;
  absent means `api_key` everywhere — zero migration, zero
  behavior change until a mode is set.
- **Transitions and history (the state machine):** current
  config (above) is the runtime source of truth; an
  append-only `sensei.assistant_auth_transitions` table is
  the history — surface kind/id (`router` name or assistant
  id), from-mode, to-mode, actor, optional reason, timestamp,
  indexed per surface. Every mode change goes through ONE
  transition service function used by CLI and daemon alike:
  it validates the TARGET kind first (the subscription
  credential resolves / the assistant login is detected;
  likewise for `api_key`), then flips current config and
  appends the history row in one transaction. A refused
  transition changes nothing and records nothing — history
  holds committed transitions only. Setting the mode a
  surface already has is an idempotent no-op (no row).
  Switching never deletes the other kind's credential from
  the keychain, so switching back needs no re-entry.
  Transitions are explicit user acts (`actor = user`): the
  daemon NEVER auto-transitions on auth failure — health
  reports the problem, the user decides. Because history is
  written by the service and not by trigger, an out-of-band
  config edit (direct SQL) creates drift: doctor compares
  current config against the latest history row and flags
  any disagreement instead of silently trusting either.
- **Surfacing, CLI-first (the #30 setup-step precedent):**
  daemon status payloads gain auth fields (assistants status,
  gateway routers list with kind + standing reuse), and
  `sensei doctor` reports each assistant/router's configured
  mode, detected state, and shadow warnings. App wizard/cards
  follow in a later phase.
- **Cost honesty in mixed installs:** the global subscription
  plan keeps pricing subscription-mode usage; API-key usage
  stays token-only until the deferred metered variant lands.
  Reports split the two by credential kind with names, never
  a fabricated money figure for API-key usage.

## Defaults taken (approve or strike)

1. Sensei does NOT conduct provider OAuth. The user logs in
   with the provider's own CLI (Claude Code, Muse, …); for
   gateway routers the user supplies the long-lived
   subscription token through the existing set-key path,
   now with a kind.
2. Mode is authoritative at spawn: subscription mode never
   inherits an API key; API-key mode never silently uses the
   subscription login. Missing credential = loud refusal
   naming the fix (the `auth.rs` Standing honesty pattern).
3. Legacy keychain account `"default"` reads as `api_key`
   forever (fallback read, kind-account writes) — existing
   installs need no action.
4. Transitions are explicit user acts recorded in history;
   the daemon never switches a surface's mode on its own,
   and a refused transition (target credential missing)
   leaves both current config and history untouched.

## Phases (implementation batch order)

0. This spec.
1. Core: `AuthMode` + trait `auth_mode`/`auth_health` +
   shadow detection; `auth_type` enum gains `subscription`
   and the loader maps `authentication_type` (resolver maps
   kind onto the pinned gateway's slots per above, keychain
   kind accounts with legacy fallback); transition service +
   `assistant_auth_transitions` history table; DDL + `dbd`
   apply. Status payloads expose kind/mode/standing/current-
   since/last-transition. Red-first tests per repo discipline.
2. Sensei: `sensei doctor` auth section (live-verified like
   the #30 builds section: current mode, since when, last
   transition, drift and shadow warnings) + set-key and
   mode-transition verbs routed through the transition
   service.
3. Spawn-env enforcement at daemon assistant launch sites.
4. App: setup wizard step + assistant/router cards show mode
   and shadow warnings.
5. Cost report split by credential kind (metered pricing
   itself stays the deferred `cost.rs` variant).

Each phase ships behind the same gates as other senseid work;
phase 1 alone is shippable and changes no default behavior.
