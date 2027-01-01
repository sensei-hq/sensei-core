Feature: Indexer live updates — the ScanProgress component/state contract

  # One shared component, three variants (mini / band / full), one state
  # (ScanState). The variant is static per mount point; runtime switching
  # happens through the state's own visibility (expanded, run status),
  # never the prop. Two modes share one subscription: attach() observes
  # passively and NEVER writes done; start() owns a run and reaches
  # done/error. Contract prose: sensei packages/state/scan/
  # scan-state.svelte.ts. Gap analysis: sensei-core/docs/analysis/
  # scenario-gaps-report-2026-12-31.md §2.

  Scenario: the footer band observes a scan it did not start, without completing it
    Given a scan is running in the daemon, started elsewhere
    When the footer band (variant "band") mounts and calls attach()
    Then it shows live queue counts from the poller snapshot
    And the state never reaches "done" while only passively attached
    And the wizard Continue button stays gated on the owned run

  Scenario: the mini variant shows counts only, and expands in place
    Given the mini variant is mounted in a sidebar
    When the user toggles expanded
    Then the same instance renders the band detail without remounting
    And the underlying subscription and run status are untouched

  Scenario: the full variant owns the run and can reach done
    Given the setup scan page mounts (variant "full")
    When start() is called
    Then unscanned roots are triggered
    And the state reaches "done" only after the queue is empty for two
      consecutive polls (1500ms fast cadence while active)
    And reaching "done" unlocks the wizard Continue action

  Scenario: passive observation oscillates on queue busyness but never completes
    Given only attach() has been called (footer mounted, setup not visited)
    When the daemon queue drains to empty
    Then the display returns to idle presentation
    And status is not "done"
    And no scan was triggered by the observation

  Scenario: concurrent attach and start join one run, never two subscriptions
    Given app boot mounts the footer effect and the setup page together
    When attach() and start() race in the same tick
    Then exactly one source subscription is opened
    And the setup trigger is not dropped
    And both callers observe the same run

  Scenario: attach is idempotent from any mount point
    Given the state is already attached
    When another surface mounts and calls attach() again
    Then the call is a no-op: no second subscription, no state reset

  Scenario: the stream fault is reported apart from daemon reachability
    Given the REST poller proves the daemon answers
    But no live SSE frame has arrived since the socket opened
    When the stream is dead behind fresh hydrated data
    Then streamFault is surfaced in the UI as its own fault state
    And daemonReachable remains true
    And the dead stream does NOT read as a finished scan (#120 regression)

  Scenario: the stream fault clears when the socket reopens
    Given a streamFault is showing
    When the socket reopens and frames flow again
    Then streamFault clears without a remount or an app restart

  Scenario: daemon unreachable degrades every variant to the same truth
    Given the daemon stops answering the poller
    When any variant (mini, band, or full) is visible
    Then it shows the unreachable state, not stale scan progress
    And when the daemon returns, the pre-existing run is re-hydrated
      merge-preserving: live progress is not rewound by the hydrate

  Scenario: navigating away mid-scan loses nothing
    Given a scan run is in progress, owned by the setup page
    When the user navigates to another screen and back
    Then the run continues server-side throughout
    And the full variant re-attaches to the same run on return
    And non-scan screens keep showing passive band/mini truth meanwhile

  # pinned: reset tears down the stream and clears the run, but keeps expanded
  Scenario: wizard reset clears the run but keeps the footer's expanded choice
    Given the footer is expanded and a run is active
    When reset() is called once for a new wizard session
    Then the stream is torn down and the run state cleared
    And expanded survives the reset

  Scenario: a reset overtaking an in-flight start retires the stale run
    Given start() is in flight (joinable promise pending)
    When reset() runs before it settles
    Then the generation guard retires that run
    And its late completion cannot resurrect stale "done" or counts

  Scenario: idle daemon earns no chatter
    Given no scan has run and the queue is empty
    When the footer stays mounted for a minute
    Then the poller has backed off to the slow cadence (15000ms)
    And no variant renders scan chrome beyond the idle presentation

  Scenario: error in the owned run surfaces in the variant that owns it
    Given start() owns a run
    When the run errors (root unreadable, daemon fault)
    Then status is "error" with the reason held on the state
    And the full variant shows the error and a retry path
    And passive variants show the fault, not a spinner forever

  # gap: sensei#136 follow-up — Tauri-Playwright pins for the variant x mount
  # matrix (footer/sidebars/setup page on a live daemon) land with the
  # screen-shell sweep suite; until then the matrix above is specified,
  # unit-pinned at the state layer only.
  Scenario: every mount point presents the same run truthfully
    Given one run in progress
    When the user visits the workspace sidebar, the observatory sidebar,
      the settings sidebar, and returns to the setup scan page
    Then mini, band, and full never disagree about reachability, fault,
      or progress of the same run
