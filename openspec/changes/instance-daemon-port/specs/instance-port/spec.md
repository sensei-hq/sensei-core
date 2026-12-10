# instance-port

How the daemon port follows `SENSEI_INSTANCE` so instance daemons coexist with prod.

## No instance

**WHEN** `SENSEI_INSTANCE` is unset or empty, **THEN** `SenseiConfig::from_env().daemon_port` is 7744 (production behavior unchanged).

## Named instances

**WHEN** `SENSEI_INSTANCE` is `e2e`, **THEN** `daemon_port` is 7746; any other non-empty name → a deterministic port in 18000..18899 derived from the name (same name, same port, every process) that is never 7744. A second call with the same name returns the same port. Matching is byte-exact (`"E2E"` is an unknown name). Unknown-name port collisions are a known non-goal — only one named instance runs at a time.

## Coexistence

**WHEN** the prod daemon (no instance) and an instance daemon run on the same machine, **THEN** they bind different ports (7744 vs the derived port) — the instance no longer has to wait for the prod port to be free.
