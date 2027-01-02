Feature: Capture & Sessions — the four ingest paths that turn folders and assistant runs into knowledge

  # pinned: scan_root_enqueues_only_git_folders
  Scenario: a scan root enqueues only git folders as scan work
    Given a scan root containing git repos, standalone folders, and libraries
    When the scan root is enqueued
    Then only the git folders are enqueued for scanning

  # pinned: scan_root_skips_excluded_subtree
  Scenario: an excluded subtree is not scanned
    Given an exclusion pattern covering a subtree
    When the scan root is enqueued
    Then the excluded subtree is skipped

  # pinned: scan_root_errors_on_nonexistent_path
  Scenario: a nonexistent scan root is an explicit error, not a silent skip
    Given a path that does not exist
    When it is added as a scan root
    Then the daemon returns an explicit error

  # pinned: a_scanned_repository_records_its_workspace_in_the_junction
  Scenario: a scanned repository is bound to its workspace through the junction
    Given a repository under a watched root
    When it finishes scanning
    Then the repository row reaches its workspace via the folder-workspace junction

  # pinned: a_second_scan_of_an_unchanged_repo_keeps_the_parse_state
  Scenario: an unchanged repo re-scan keeps its parse state
    Given a repo that was scanned before
    When it is scanned again without changes
    Then the previous parse state is preserved end-to-end

  # pinned: a_batch_resolves_against_the_watchers_own_roots_without_a_database
  Scenario: the watcher resolves a batch against its own registered roots
    Given a watcher with registered roots
    When a batch of filesystem events arrives
    Then the batch resolves against the watcher's own roots without a database round-trip

  # pinned: a_watcher_batch_is_never_exhaustive
  Scenario: a watcher batch is bounded
    Given a burst of filesystem events
    When the watcher collapses the burst into a pass
    Then no batch is treated as exhaustive of the root

  # pinned: hook_event_returns_decodable_json_ack
  Scenario: a hook event persists as a decodable row and acks
    Given a Claude Code hook fires
    When it is ingested at the hooks endpoint
    Then the event is acknowledged with a decodable payload response

  # pinned: enrich_assistant_events_derives_attrs_from_own_payload
  Scenario: assistant events are enriched from their own payload
    Given raw assistant events
    When they are enriched
    Then derived attributes come from the event payload itself

  # pinned: analyze_workspace_enriches_sessions_and_writes_turns
  Scenario: the analyzer materialises sessions and writes turns
    Given pending assistant events
    When the analyzer tick materialises sessions
    Then sessions are enriched and turns are written

  # gap: sensei#143
  Scenario: a secret-bearing prompt is redacted at capture
    Given a prompt payload matching the secret pattern list
    When it is captured
    Then the payload is redacted and the redaction is logged
    And nothing egresses to a remote host

  # gap: sensei#143
  Scenario: a branch switch flips the active view to the target branch
    Given a folder scanned on branch "main"
    When the git HEAD moves to "feat-x"
    Then unchanged rows are re-tagged for feat-x
    And added files are enqueued as new scan work
    And the historical main rows stay tagged main

  # gap: sensei#143
  Scenario: Claude Code's usage is captured at the source by the plugin's usage mod
    Given a Claude Code session with the sensei plugin's usage mod loaded
    When a turn ends
    Then a SessionMeasure event carries the context fill, rate-limit windows and /cost total
    And a TurnComplete event carries the turn's four token counts and its model

  # pinned: a_measure_without_a_cost_ledger_yields_none_never_zero
  Scenario: an absent cost is recorded as absent, never as zero
    Given a SessionMeasure with no cost ledger
    When it is ingested
    Then no cost is written for the session

  # pinned: raise_session_list_cost_keeps_the_largest_total
  Scenario: list-price cost is kept apart from billed cost and never regresses
    Given a session whose measures report /cost totals 1.25, then 4.5, then a late 2.0
    When they are ingested
    Then activity.sessions.list_cost_usd is 4.5
    And activity.sessions.metered_cost is not written

  # pinned: a_drained_session_measure_raises_the_session_list_cost
  # gap: sensei#143
  Scenario: a usage event that missed the daemon lands the same once drained
    Given the daemon was unreachable when a SessionMeasure was posted
    When the capture spool is drained
    Then the session's list cost reflects that measure

  # pinned: claude_tokens_sums_usage_including_cache
  # pinned: extract_tokens_sums_cache_and_reasoning_else_none
  # pinned: parse_otel_tokens
  # pinned: extract_tokens_sums_request_usage_and_prefers_cumulative
  # pinned: fixture_reports_model_cwds_and_split_tokens
  # pinned: session_tokens_aggregate_turn_usage_split
  # pinned: parse_session_shutdown_tokens
  Scenario: every assistant adapter meets the usage & cost contract
    Given an assistant adapter other than Claude Code
    When its sessions are captured
    Then tokens are split fresh / cache read / cache write / output with the model
    And billed cost and list-price cost land in their own columns, or stay NULL

  # pinned: watch_targets_cover_consented_existing_sources_only
  # pinned: only_consented_sources_are_walked
  Scenario: transcript scanning is scoped and reviewed as a task
    Given the transcript-scanning path
    When its review task exists
    Then it is scoped, estimated, and scheduled

  # pinned: a_new_family_joins_through_the_adapter_seam
  Scenario: a non-Claude assistant family joins through the adapter seam
    Given a new assistant family
    When an adapter is authored following the trait
    Then events ingest without changes to shared daemon code

  # gap: sensei#143 (C-13 mods install path is sensei-side)
  Scenario: Claude "mods" install path and migration are verified
    Given a Claude "mods" enabled machine
    When the capture path is exercised
    Then the mods install path works and migrations from plugin hooks are verified
