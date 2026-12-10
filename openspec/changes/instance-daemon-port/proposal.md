# Proposal: instance-daemon-port

## Why

`SenseiConfig::from_env()` always sets `daemon_port: DAEMON_PORT` (7744) and documents "The daemon port is NOT affected — only one instance can run at a time". That single constraint is why the e2e harness must stop the user's brew-managed prod daemon before spawning its own instance daemon on the same port (sensei issue #14): test runs disrupt the live install and broke a live lease. Instance isolation currently means DB + data dir only; the port is the last shared resource.

## What Changes

- `SenseiConfig::from_env()` derives `daemon_port` from the instance: no instance → 7744 (unchanged prod behavior); a named instance → a deterministic per-instance port from the small reserved block above 7744, so an instance daemon can bind alongside the prod daemon on the same machine.
- The derivation is a pure, unit-tested function (`daemon_port_for_instance`) with the one instance the harness uses pinned (`e2e` → 7745; the cold setup reuses the same name, inspect sets none), and unknown names mapped deterministically (FNV-1a, hand-rolled) into a reserved block above 7744.
- The stale doc sentence ("only one instance can run at a time") is corrected to state what isolation now covers (DB, data dir, port).

## Capabilities

### New Capabilities

- `instance-port`: how the daemon port follows `SENSEI_INSTANCE` so instance daemons coexist with prod.

### Modified Capabilities

- None.

## Impact

- Affected code: `crates/foundation/src/config.rs` (`SenseiConfig::from_env`, +1 pure function, +unit tests, doc fix). No API, schema, or binary change; the launchd prod service (no instance) is unaffected by construction.
- Clients that guess the port (the `SENSEI_DAEMON_URL` default of `http://127.0.0.1:7744` in `resolve_daemon_url`, and any JS hardcoding) are out of scope for this change — the harness sets them explicitly; the companion consumer change (sensei #14) covers that side.
- Released as a core patch in this batch; the sensei pin bump is owned by the companion change.
