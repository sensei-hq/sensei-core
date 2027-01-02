Feature: Relay — the three relay drivers and the unbuilt desktop screen

  # gap: sensei-core#95 — was pinned: plan_update_maps_entries_to_segments_with_state (no test by that name; #81 sweep)
  Scenario: a plan update maps entries to segments with state
    Given an ACP plan update with entries
    When it is mapped
    Then each entry becomes a segment with the correct state

  # gap: sensei-core#95 — was pinned: empty_plan_maps_to_empty_outline (no test by that name; #81 sweep)
  Scenario: an empty plan maps to an empty outline
    Given an empty ACP plan
    When it is mapped
    Then the outline is empty

  # gap: sensei-core#95 — was pinned: plan_entry_state_covers_all_statuses (no test by that name; #81 sweep)
  Scenario: plan entry state covers all ACP statuses
    Given ACP plan entries with all statuses
    When their states are mapped
    Then each maps to the correct SegmentState

  # gap: sensei-core#95 — was pinned: plan_projection_carries_only_content_no_meta_no_detail (no test by that name; #81 sweep)
  Scenario: the plan projection carries only content, no meta, no detail
    Given an ACP plan entry with meta and detail
    When it is projected
    Then only the content is carried

  # gap: sensei-core#95 — was pinned: tool_call_update_never_projects_code_or_args (no test by that name; #81 sweep)
  Scenario: a tool call update never workspaces code or args
    Given an ACP tool call update
    When it is projected
    Then code and args are not projected

  # gap: sensei-core#95 — was pinned: tool_call_update_variant_never_projects (no test by that name; #81 sweep)
  Scenario: a tool call update variant never workspaces
    Given an ACP tool call update variant
    When it is projected
    Then the variant is not projected

  # gap: sensei-core#95 — was pinned: message_and_thought_chunks_never_project (no test by that name; #81 sweep)
  Scenario: message and thought chunks never workspace
    Given ACP message and thought chunks
    When they are projected
    Then they are not projected

  # gap: sensei-core#95 — was pinned: id_is_acp_and_capability_is_acp (no test by that name; #81 sweep)
  Scenario: the ACP driver id is "acp" and capability is ACP
    Given the ACP driver
    When its id and capability are read
    Then id is "acp" and capability is ACP

  # gap: sensei-core#95 — was pinned: observe_update_runs_the_pure_mapping (no test by that name; #81 sweep)
  Scenario: observe update runs the pure mapping
    Given an ACP session update
    When observe update runs
    Then it runs the pure mapping

  # gap: sensei-core#95 — was pinned: drive_step_is_unsupported_observe_only (no test by that name; #81 sweep)
  Scenario: the ACP driver drive step is unsupported — observe only
    Given the ACP driver
    When drive step is called
    Then it returns unsupported (observe only)

  # gap: sensei-core#95 — was pinned: id_is_claude_and_capability_is_hooks (no test by that name; #81 sweep)
  Scenario: the Claude driver id is "claude" and capability is hooks
    Given the Claude driver
    When its id and capability are read
    Then id is "claude" and capability is hooks

  # gap: sensei-core#95 — was pinned: drive_step_with_stub_cmd_captures_zero_exit (no test by that name; #81 sweep)
  Scenario: the Claude driver drive step with stub cmd captures zero exit
    Given the Claude driver with a stub command
    When drive step runs
    Then it captures exit 0

  # gap: sensei-core#95 — was pinned: drive_step_with_bogus_cmd_is_spawn_error (no test by that name; #81 sweep)
  Scenario: the Claude driver drive step with bogus cmd is a spawn error
    Given the Claude driver with a bogus command
    When drive step runs
    Then it is a spawn error

  # gap: sensei-core#95 — was pinned: recent_activity_is_running (no test by that name; #81 sweep)
  Scenario: recent activity maps to running
    Given recent agent activity
    When the fallback driver observes
    Then it is running

  # gap: sensei-core#95 — was pinned: stale_activity_is_idle (no test by that name; #81 sweep)
  Scenario: stale activity maps to idle
    Given stale agent activity
    When the fallback driver observes
    Then it is idle

  # gap: sensei-core#95 — was pinned: no_activity_is_idle (no test by that name; #81 sweep)
  Scenario: no activity maps to idle
    Given no agent activity
    When the fallback driver observes
    Then it is idle

  # gap: sensei-core#95 — was pinned: terminal_is_done_regardless_of_recency (no test by that name; #81 sweep)
  Scenario: terminal state is done regardless of recency
    Given a terminal agent state
    When the fallback driver observes
    Then it is done

  # gap: sensei-core#95 — was pinned: exact_boundary_is_running (no test by that name; #81 sweep)
  Scenario: the exact boundary is running
    Given activity exactly at the boundary
    When the fallback driver observes
    Then it is running

  # gap: sensei-core#95 — was pinned: just_past_boundary_is_idle (no test by that name; #81 sweep)
  Scenario: just past the boundary is idle
    Given activity just past the boundary
    When the fallback driver observes
    Then it is idle

  # gap: sensei-core#95 — was pinned: future_timestamp_is_running_not_panic (no test by that name; #81 sweep)
  Scenario: a future timestamp is running, not a panic
    Given a future timestamp
    When the fallback driver observes
    Then it is running, not a panic

  # gap: sensei-core#95 — was pinned: now_exactly_is_running (no test by that name; #81 sweep)
  Scenario: now exactly is running
    Given activity timestamped now
    When the fallback driver observes
    Then it is running

  # gap: sensei-core#95 — was pinned: huge_gap_is_idle (no test by that name; #81 sweep)
  Scenario: a huge gap is idle
    Given a huge time gap since last activity
    When the fallback driver observes
    Then it is idle

  # gap: sensei-core#95 — was pinned: zero_idle_after_only_now_is_running (no test by that name; #81 sweep)
  Scenario: zero idle after only now is running
    Given only a now timestamp
    When the fallback driver observes
    Then it is running

  # gap: sensei-core#95 — was pinned: coarse_maps_to_honest_relay_status (no test by that name; #81 sweep)
  Scenario: coarse observe maps to an honest relay status
    Given coarse observation data
    When the fallback driver observes
    Then the relay status is honest

  # gap: sensei-core#95 — was pinned: idle_relay_status_needs_attention (no test by that name; #81 sweep)
  Scenario: an idle relay status needs attention
    Given an idle relay status
    When it is evaluated
    Then it needs attention

  # gap: sensei-core#95 — was pinned: id_carries_underlying_tool (no test by that name; #81 sweep)
  Scenario: the fallback driver id carries the underlying tool
    Given the fallback driver wrapping a tool
    When its id is read
    Then it carries the underlying tool

  # gap: sensei-core#95 — was pinned: bare_fallback_id_when_no_tool (no test by that name; #81 sweep)
  Scenario: bare fallback id when no underlying tool
    Given the fallback driver with no tool
    When its id is read
    Then it is bare

  # gap: sensei-core#95 — was pinned: drive_step_is_unsupported_observe_coarse (no test by that name; #81 sweep)
  Scenario: the fallback driver drive step is unsupported — observe coarse
    Given the fallback driver
    When drive step is called
    Then it returns unsupported (observe coarse)

  # gap: sensei-core#95 — was pinned: coarse_observe_runs_the_pure_core (no test by that name; #81 sweep)
  Scenario: coarse observe runs the pure core
    Given the fallback driver
    When coarse observe runs
    Then it runs the pure core

  # gap: sensei-core#95 — was pinned: driver_for_returns_claude_backend (no test by that name; #81 sweep)
  Scenario: the driver factory returns the Claude backend for the claude config
    Given the agent config for claude
    When the driver factory runs
    Then it returns the Claude backend

  # gap: sensei-core#95 — was pinned: driver_for_carries_cfg_agent_cmd (no test by that name; #81 sweep)
  Scenario: the driver factory carries the agent cmd from config
    Given a config with agent_cmd
    When the driver factory runs
    Then the driver carries the cmd

  # built in the dōjō, unverified in production (D27)
  # gap: sensei-core#95
  Scenario: the mobile relay shows live drive progress
    Given a running drive
    When the dōjō's run detail opens
    Then it shows heartbeats, progress, gates and nudges in real time
    Built at (app)/you/(inbox)/runs/[run_id] over v1/…/relay/session; no
    production run has been observed yet.

  # gap: sensei-core#95
  Scenario: the desktop relay screen shows the plan and live drive
    Given a run with a registered plan
    When the desktop relay screen opens
    Then it shows the plan graph and live drive progress
    This is greenfield — unbuilt, no test.
