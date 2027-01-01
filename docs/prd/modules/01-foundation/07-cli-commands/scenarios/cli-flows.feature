Feature: CLI user flows — the sensei command surface as users drive it

  # This module had zero scenarios before 2026-12-31 (gap report §1).
  # Pins are marked gap: where the flow is specified but no test yet
  # executes it; a pin is only claimed where a test name is known to exist.

  # gap: sensei#86 item 6 — canonical naming decision pending; scenarios
  # below use the singular canonical forms (auth, models, builds).
  Scenario: auth status reports the signed-in identity without a daemon
    Given a completed login on this machine
    When the user runs `sensei auth status`
    Then it prints the account email and user id
    And it does not require the daemon to be running

  Scenario: auth status with no login says so plainly and exits non-zero-safe
    Given no login has ever completed on this machine
    When the user runs `sensei auth status`
    Then it reports "not signed in"
    And it exits with a documented non-zero code the shell can branch on

  Scenario: auth renew refreshes an expired session in place
    Given a login whose session has expired
    When the user runs `sensei auth renew`
    Then the session is refreshed without re-entering credentials
    And a subsequent `auth status` shows the same identity

  Scenario: auth renew with no refresh path fails with the recovery step named
    Given a login that cannot be renewed (revoked or malformed stored state)
    When the user runs `sensei auth renew`
    Then it fails naming the exact next step (re-login command)
    And it does not silently fall back to a different identity

  Scenario: identity is per-account, never a hardcoded local default
    Given user A signed in on this machine earlier
    When user B signs in with a different account
    Then every user-scoped surface (profile, plan, workspace ownership)
      resolves to B's id
    And no surface falls back to A's stored plan or profile

  Scenario: models list shows what is installed and what each is for
    Given two models installed locally
    When the user runs `sensei models list`
    Then both are listed with size and role
    And a not-installed required model is named as missing, not omitted

  Scenario: models pull installs the named model and reports progress truthfully
    Given a model the user names, not yet installed
    When the user runs `sensei models pull <name>`
    Then progress reflects bytes actually received
    And completion is reported only after the model verifies locally

  Scenario: models pull of an unknown name fails before any download
    When the user runs `sensei models pull <typo-name>`
    Then it fails immediately naming the unknown model
    And suggests the closest known name
    And downloads nothing

  Scenario: builds status reports per-workspace build footprint
    Given builds exist for two workspaces
    When the user runs `sensei builds status`
    Then each workspace's footprint is listed separately
    And the total matches the sum of the parts

  Scenario: builds reclaim frees the named workspace without touching others
    Given build output exists for workspaces A and B
    When the user runs `sensei builds reclaim A`
    Then A's footprint is freed and reported
    And B's build output is untouched

  Scenario: upgrade check reports currency without mutating anything
    When the user runs `sensei upgrade --check`
    Then it reports current vs latest version
    And no files change

  Scenario: upgrade applies the released version and verifies the result
    Given a newer release exists
    When the user runs `sensei upgrade`
    Then the new binary is installed and its version self-reports the new one
    And a failed verification leaves the previous binary working

  Scenario: doctor surfaces each unhealthy subsystem with its fix
    Given the daemon is down and the index is stale
    When the user runs `sensei doctor`
    Then each problem is listed with the command that fixes it
    And healthy subsystems are reported healthy, not omitted

  Scenario: global flags are never shadowed by workspace-local config
    Given a workspace config that sets a global flag differently
    When the user runs a command with the global flag set explicitly
    Then the explicit global value wins
    And the tracker globals and the command agree on each flag's home

  # gap: sensei#86 item 3 — scaffold relocation to scripts/ and whatever
  # replaces it in the shipped binary is undecided. Specified here so the
  # decision lands against a contract, not around one:
  Scenario: project scaffolding is reachable from the shipped tool or not at all
    Given a fresh machine with only the released binary installed
    When the user looks for the scaffold entry point
    Then either it exists in the shipped command tree and works end-to-end
    Or it is absent from help, docs, and completions entirely
    And no documented command dead-ends on a missing binary
