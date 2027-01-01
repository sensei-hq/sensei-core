Feature: Resource guardrails — the daemon refuses work it cannot finish safely

  # Defines done for sensei-core#53. Zero scenarios before 2026-12-31
  # (gap report §1). Guardrails are system-flow behaviour: thresholds,
  # refusals, pauses — each must be observable, never silent.

  # gap: sensei-core#53
  Scenario: low disk refuses a scan before it starts, naming the shortfall
    Given free disk below the guardrail threshold for a full scan
    When a scan is requested
    Then it is refused before any file is parsed
    And the refusal states required vs available space
    And doctor reports the same condition with its remedy

  # gap: sensei-core#53
  Scenario: disk filling mid-scan pauses rather than corrupting the graph
    Given a scan in progress with disk above threshold
    When free disk drops below threshold mid-scan
    Then the scan pauses at a file boundary
    And already-indexed state remains valid and queryable
    And resuming after space is freed completes the same scan

  # gap: sensei-core#53
  Scenario: memory pressure pauses indexing and resumes cleanly
    Given indexing in progress
    When memory pressure crosses the guardrail threshold
    Then indexing pauses without losing the run
    And user-facing reads (graph queries) stay responsive throughout
    And when pressure subsides, indexing resumes to completion

  # gap: sensei-core#53
  Scenario: guardrail thresholds have one home and doctor agrees with enforcement
    Given a threshold configured in one place
    When doctor evaluates disk and memory health
    Then doctor's verdict matches what enforcement would do at that moment
    And no second, divergent threshold exists in the diagnostics path

  # gap: sensei-core#53
  Scenario: the user is told, in the surface they are looking at, why work paused
    Given a scan paused by a guardrail while the user watches the setup page
    When the pause occurs
    Then the scan surface names the guardrail and the measured value
    And offers the remedy (free space / wait) in place
    And a background pause with nobody watching is surfaced at next open,
      not dropped
