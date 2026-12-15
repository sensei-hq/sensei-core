# assistant-auth-modes

## ADDED Requirements

### Requirement: Per-surface auth mode, API key by default

Every gateway router SHALL carry a credential kind —
`api_key` or `subscription` — in `gateway.routers.
authentication_type` (the `sensei.auth_type` enum, extended
with `subscription`; default `api_key`), mapped through the
config loader into the runtime router config. Routers typed
`none` (local) SHALL be untouched by this capability. Current
config (this column for routers, `assistants.auth_modes` for
assistants) SHALL be the runtime source of truth for mode;
transition history (below) SHALL NOT drive runtime behavior. Every CLI assistant SHALL have a
configured auth mode — `api_key` or `subscription` — defaulting
to `api_key` when unset. Mode is per router/per assistant:
a mixed install (some API-key, some subscription) SHALL be
valid at all times, and setting one surface's mode SHALL NOT
affect another's. Absent configuration SHALL reproduce today's
behavior exactly: no migration, no behavior change.

#### Scenario: fresh install defaults to API key everywhere

- **WHEN** no credential kind or assistant mode is configured
- **THEN** every router resolves credentials as today and
  every assistant reports mode `api_key`

#### Scenario: mixed install

- **WHEN** one router is `subscription`, another is `api_key`,
  and one assistant is `subscription`
- **THEN** each resolves and reports only its own kind, and
  the API-key surfaces behave as today

### Requirement: Auth mode transitions, both directions

A surface's mode SHALL change only through one transition
operation (used by CLI and daemon alike) in either direction
— `api_key` → `subscription` and `subscription` → `api_key`.
The operation SHALL validate the TARGET kind before
committing: for a gateway router the target credential must
resolve (credential store or configured env var); for a CLI
assistant the target state must hold (login detected for
`subscription`, credential resolvable for `api_key`). On
success it SHALL update current config and append the
history row in one transaction. Switching SHALL NOT delete
the other kind's stored credential. Transitions SHALL be
explicit user acts: the daemon SHALL NOT change any surface's
mode on its own, including on authentication failure.

#### Scenario: API key to subscription

- **WHEN** a surface on `api_key` is transitioned to
  `subscription` and the subscription credential/login
  resolves
- **THEN** current config reads `subscription`, one history
  row records the transition, and the API-key credential
  remains stored for a later switch back

#### Scenario: subscription back to API key

- **WHEN** a surface on `subscription` is transitioned to
  `api_key` and the API key resolves (without re-entry, from
  the retained credential or env)
- **THEN** current config reads `api_key` and a second
  history row records the reverse transition

#### Scenario: transition refused when target credential is missing

- **WHEN** a transition's target credential does not resolve
  or the target login is not detected
- **THEN** the transition is refused naming the missing
  credential/login and where to set it, current config is
  unchanged, and NO history row is written

#### Scenario: same-mode set is a no-op

- **WHEN** a surface already on `subscription` is set to
  `subscription` again
- **THEN** it reports the current state and writes no
  history row — history holds actual transitions only

### Requirement: Transition history

Every committed transition SHALL append one row to
`sensei.assistant_auth_transitions` — surface kind and id
(router name or assistant id), from-mode, to-mode, actor,
optional reason, and timestamp — indexed per surface. The
table SHALL be append-only through the store API (no update
or delete path). Rows SHALL NOT contain secret values.
History SHALL be queryable per surface (latest first), and
the latest row's to-mode SHALL agree with current config;
disagreement means out-of-band config change (drift), which
surfacing SHALL flag rather than silently trust either side.

#### Scenario: history answers "how did we get here"

- **WHEN** a surface has transitioned `api_key` →
  `subscription` → `api_key`
- **THEN** its history lists both rows in order with actor
  and timestamps, and probing the surface names the current
  mode, since when, and the last transition

#### Scenario: drift is flagged

- **WHEN** current config is edited outside the transition
  operation so it disagrees with the latest history row
- **THEN** doctor/status flags the drift naming both values;
  runtime behavior follows current config

### Requirement: Gateway subscription credentials

A router whose kind is `subscription` SHALL resolve its
credential from the OS credential store slot for that kind
(keychain account naming the kind) or the router's configured
env var, with the same resolution precedence as API-key
routers. Adapters SHALL send a subscription credential with
the provider's bearer/OAuth auth shape and an API key with
today's shape; the kind, not the adapter guess, SHALL decide
the shape. The keychain account `"default"` SHALL read as the
`api_key` credential for backward compatibility; writes SHALL
use the kind account. No secret value SHALL appear in the
database, logs, or status payloads — kind and standing only.

#### Scenario: subscription router sends bearer auth

- **WHEN** a `subscription` router's credential resolves
- **THEN** requests carry the provider subscription/bearer
  auth shape, and an `api_key` router's requests are
  unchanged

#### Scenario: legacy keychain keeps working

- **WHEN** a router has a key stored under the legacy
  `"default"` account and no kind account
- **THEN** the router resolves that key as its `api_key`
  credential exactly as before this change

#### Scenario: missing subscription credential refuses loudly

- **WHEN** a `subscription` router has no resolvable
  credential
- **THEN** routing reports the router unusable naming the
  missing subscription credential — never a silent fall back
  to an API key from anywhere

### Requirement: Assistant auth health and shadow detection

Each CLI assistant adapter SHALL report its configured auth
mode and a filesystem-only auth health check: detected login
state from the adapter's own on-disk state, with no network
access and no secret values in the report. When the
configured or detected mode is `subscription` and a provider
API-key variable (the adapter's declared list) is present in
the daemon environment, the check SHALL report a shadowed
subscription naming the variable and the remedy. When mode is
`api_key` and no credential resolves, the check SHALL report
the missing credential naming where to set it.

#### Scenario: shadowed subscription is named

- **WHEN** an assistant is set to `subscription`, its CLI
  login state is present on disk, and its provider API-key
  variable is exported in the daemon environment
- **THEN** auth health reports the shadowed subscription,
  naming the variable — never "healthy"

#### Scenario: API-key assistant without a credential

- **WHEN** an assistant is set to `api_key` and neither the
  credential store nor the environment provides its key
- **THEN** auth health fails naming the missing key and
  where to set it

#### Scenario: subscription assistant with clean env

- **WHEN** an assistant is set to `subscription`, its login
  state is on disk, and no provider API-key variable is set
- **THEN** auth health reports subscription mode active

### Requirement: Mode-authoritative spawn environment

Where the daemon spawns an assistant process, the spawn
environment SHALL be built from the assistant's configured
mode by a pure function of (adapter, mode, resolved
credential): `subscription` removes the adapter's provider
API-key variables so the CLI's own subscription login
applies; `api_key` sets the provider variable from credential
resolution. A missing required credential SHALL fail the
spawn before any process starts, naming the remedy. The
spawn SHALL NOT silently fall back across kinds in either
direction. Plugin-management and other non-session commands
SHALL be unaffected.

#### Scenario: subscription spawn strips the API key

- **WHEN** a `subscription` assistant is spawned and its
  provider API-key variable is set in the daemon environment
- **THEN** the child environment lacks that variable and the
  CLI's subscription login applies

#### Scenario: API-key spawn injects the resolved key

- **WHEN** an `api_key` assistant is spawned and its key
  resolves from the credential store
- **THEN** the child environment carries the key under the
  provider variable, sourced from the store, not the config

#### Scenario: missing credential never spawns

- **WHEN** an `api_key` assistant's key resolves nowhere
- **THEN** no process starts and the error names where to
  set the key

### Requirement: Doctor and status surfacing

Daemon status for assistants and gateway routers SHALL
include each surface's auth mode/kind, standing, current-
since timestamp, and last transition (from, to, actor, when)
when history exists. The CLI doctor SHALL report, per
assistant and per router, the configured mode, detected
state, last transition, any drift against history, and any
shadow warning — read-only, with no secret values. Setting a
mode SHALL go through the transition operation (validation,
history) and SHALL be possible from the CLI without editing
files or SQL by hand; setting a subscription credential
SHALL use the existing set-key path with its kind.

#### Scenario: doctor names the shadow

- **WHEN** `sensei doctor` runs on an install with a
  shadowed subscription
- **THEN** the assistant's line names mode `subscription`,
  the shadowing variable, and exits with the section
  reporting the problem — not silently healthy

### Requirement: Mixed-mode cost honesty

Cost reporting SHALL keep pricing subscription-mode usage
from the configured subscription plan (`cost.subscription`)
and SHALL report API-key usage as tokens only until metered
pricing exists — split by credential kind where usage is
recorded by surface. No report SHALL publish a money figure
for API-key usage derived by applying subscription pricing
to it, and none SHALL fabricate per-token prices.

#### Scenario: mixed install cost report

- **WHEN** usage exists on both a subscription router and an
  API-key router
- **THEN** the cost report shows the subscription-allocated
  figure and the API-key token counts as separate, labeled
  quantities
