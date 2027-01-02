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

  # pinned: memory_pressure_trips_at_the_limit_and_zero_disables
  # pinned: process_rss_reads_self_and_misses_the_dead
  Scenario: memory pressure is measured against one ceiling, 0 disables it
    Given a daemon RSS measurement and a configured limit
    When pressure is assessed
    Then at-or-over the limit is pressure, below it is not
    And a limit of 0 disables the guardrail (never always-defers)
    And a live process's RSS reads back; a dead pid reads None

  # gap: sensei#146 — pause/resume wiring around the predicate is daemon-side
  Scenario: memory pressure pauses indexing and resumes cleanly
    Given indexing in progress
    When memory pressure crosses the guardrail threshold
    Then indexing pauses without losing the run
    And user-facing reads (graph queries) stay responsive throughout
    And when pressure subsides, indexing resumes to completion

  # pinned: assess_trips_on_either_bound_critical_first
  Scenario: thresholds have one home; assessment trips on either bound, critical first
    Given thresholds defined once (bytes and fraction bounds, warn and critical)
    When a volume measurement is assessed
    Then breaching either bound trips its level
    And critical is reported over warn when both trip
    And no second, divergent threshold set exists in the diagnostics path
    # Doctor/health surfacing of this verdict is the sensei-side slice.

  # pinned: measure_footprint_breaks_out_logs_and_backups
  Scenario: the sensei footprint is measurable by part
    Given a sensei dir with logs, rotations and pre-reconcile backups
    When the footprint is measured
    Then total sensei-dir bytes, log bytes, backup bytes and backup count
      are reported separately
    And a builds-volume root, when given, is measured on its own

  # pinned: backup_prune_candidates_keep_the_newest_never_zero
  Scenario: backup pruning never candidates the newest backups
    Given five pre-reconcile backups and a keep-newest of three
    When prune candidates are computed
    Then exactly the two oldest are candidates
    And a keep setting of zero still protects the newest backup
    And keeping more than exist candidates nothing

  # pinned: prune_backups_deletes_only_candidates_and_reports
  # pinned: prune_backups_names_failures_instead_of_masking
  Scenario: prune execution deletes only candidates and reports every outcome
    Given five backups on disk and a keep-newest of three
    When pruning runs
    Then the two oldest are removed and their bytes reported freed
    And the three kept backups remain on disk
    And a removal that fails is named in the report, never swallowed
    And a missing backups directory reports empty, not error

  # pinned: only_critical_defers_indexing
  Scenario: only a Critical guardrail defers indexing
    Given an assessed free-space level
    When the deferral decision is taken
    Then indexing defers at Critical and only at Critical
    And capture paths never consult this decision (capture never defers)

  # gap: sensei-core#53
  Scenario: the user is told, in the surface they are looking at, why work paused
    Given a scan paused by a guardrail while the user watches the setup page
    When the pause occurs
    Then the scan surface names the guardrail and the measured value
    And offers the remedy (free space / wait) in place
    And a background pause with nobody watching is surfaced at next open,
      not dropped
