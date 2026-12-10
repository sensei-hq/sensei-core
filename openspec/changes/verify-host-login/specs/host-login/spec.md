# Spec Delta

## Purpose

The daemon connects over TCP with the configured URL and credentials from the environment. This capability verifies that exact path independently of the container's trusted local connections, so a volume-fixed password that no longer matches `~/.sensei/.env` is reported by name instead of surfacing as a degraded daemon.

## ADDED Requirements

### Requirement: Host login connects like the daemon

The probe SHALL connect using the same URL the daemon uses (the configured database URL), run `select 1`, and report success only when the query answers.

#### Scenario: Correct credentials log in

- **WHEN** the database answers on the configured URL with the environment credentials
- **THEN** the probe returns success

#### Scenario: Wrong password is classified, not raw

- **WHEN** Postgres rejects the login with `password authentication failed`
- **THEN** the probe returns the password-auth variant carrying Postgres's error text

### Requirement: Classification covers the reset path

The probe SHALL distinguish password-auth rejection from any other failure (unreachable, timeout, other SQL error), so the caller can show the password-reset remedy only for auth failure and the raw error otherwise.

#### Scenario: Unreachable port is not an auth failure

- **WHEN** the connection fails for a reason other than password authentication
- **THEN** the probe returns the other-failure variant carrying the error, never the password-auth variant

### Requirement: No secrets in the classified outcome

The classified outcome SHALL carry Postgres's error text but SHALL NOT carry the password value.

#### Scenario: Remedy inputs contain no password

- **WHEN** the probe returns the password-auth variant
- **THEN** the variant's text contains Postgres's message and no `PGPASSWORD` value
