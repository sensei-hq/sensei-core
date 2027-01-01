Feature: Dojo bind — a workspace joins the dōjō and round-trips its governance

  # Defines done for sensei-core#49. The sync substrate and pack adoption
  # are specified in dojo-consoles.feature / dojo-governance-authoring.feature;
  # the user-visible bind loop (prompt -> bind -> adopt -> echo) was absent
  # (gap report §1). Scenarios here are the first cross-repo flow set:
  # daemon state must be observable identically from app and CLI.

  # gap: sensei-core#49
  Scenario: an unbound workspace in a dōjō stack is offered the bind, once
    Given a workspace detected as part of a dōjō stack, not yet bound
    When the user opens the workspace
    Then a single bind offer names the dōjō and what binding adopts
    And declining dismisses the offer for this workspace, without penalty

  # gap: sensei-core#49
  Scenario: binding adopts the pack at the workspace and echoes it back
    Given the user accepts the bind offer
    When the bind completes
    Then the stack's pack is adopted at the workspace
    And the app reads the adopted pack back from the daemon and shows it
    And the CLI reports the same adopted pack for the same workspace

  # gap: sensei-core#49
  Scenario: a governance edit round-trips dojo -> workspace -> dojo
    Given a bound workspace with an adopted pack
    When an editor changes a checker rule at the dōjō
    Then the workspace's next sync reflects the change
    And the effective rule shown in the workspace matches the dōjō's
    And a conflicting local edit is surfaced as conflict, never silently won

  # gap: sensei-core#49
  Scenario: binding is per-workspace; one workspace's bind never binds its siblings
    Given two workspaces in the same stack
    When the user binds only the first
    Then the second remains unbound and still gets its own offer
    And unbinding the first does not disturb the second

  # gap: sensei-core#49
  Scenario: unbind stops adoption without deleting local governance history
    Given a bound workspace with adopted rules in effect
    When the user unbinds
    Then further dōjō changes no longer arrive
    And rules already adopted stay in effect locally until edited
    And the workspace's governance history remains intact and readable

  # gap: sensei-core#49
  Scenario: bind state survives app restart and daemon restart identically
    Given a bound and an unbound workspace
    When the app and daemon both restart
    Then each workspace re-reads its bind state from the daemon
    And neither is prompted again, nor silently unbound
