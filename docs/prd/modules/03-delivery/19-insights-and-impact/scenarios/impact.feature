Feature: Insights & Impact — the impact endpoint and the unbuilt tables
 
   # gap: sensei#155 (was NO TEST: get_project_impact_endpoint)
   Scenario: the workspace impact endpoint returns the verdict, trend and source memory
    Given a workspace with FTR history and a verdict
    When the impact endpoint is called
    Then it returns the verdict, the trend markers and the source memory link

  # gap: sensei#155 (was NO TEST: list_impact_verdicts)
  Scenario: listing impact verdicts returns the workspace's verdicts
    Given a workspace with several impact verdicts
    When the list endpoint is called
    Then it returns all verdicts

  # gap: sensei#155 (was NO TEST: create_impact_verdict)
  Scenario: creating an impact verdict stores it
    Given a workspace
    When an impact verdict is created
    Then it is stored and can be listed

  # gap: sensei#155 (was NO TEST: decide_impact_verdict)
  Scenario: deciding an impact verdict updates its state
    Given a pending impact verdict
    When it is decided
    Then its state updates

  # gap: sensei#155 (was NO TEST: tool_insights_endpoint)
  Scenario: the observatory tool-insights endpoint returns tool-level insights
    Given tool usage and verdict data
    When the tool-insights endpoint is called
    Then it returns the curated insights

  # gap: sensei#155
  Scenario: the insights table stores the synthesised narration
    Given the insights table exists
    When a narration is synthesised
    Then it is stored with its cache key
    This is unbuilt — no `insights` table in DDL.

  # gap: sensei#155
  Scenario: applied_recommendations records what was applied and when
    Given the applied_recommendations table exists
    When a recommendation is applied
    Then it is recorded with the applied timestamp
    This is unbuilt — no `applied_recommendations` table in DDL.

  # gap: sensei#155
  Scenario: impact_regressions records FTR regressions tied to a change
    Given the impact_regressions table exists
    When an FTR regression is detected
    Then it is recorded with the change context
    This is unbuilt — no `impact_regressions` table in DDL.

  # gap: sensei#155
  Scenario: GET /api/impact returns the cross-workspace impact summary
    Given the impact endpoint is built
    When it is called
    Then it returns the cross-workspace summary
    This is unbuilt — no `GET /api/impact` route.

  # gap: sensei#155
  Scenario: the full-screen impact alert surfaces a critical regression
    Given a critical FTR regression
    When the alert fires
    Then the full-screen alert renders with the revision
    This is the C-8 gap — impact-alert full-screen unbuilt.
