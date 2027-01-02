Feature: Analyzer — the incremental scheduler tick and enrichment contract

  # gap: sensei-core#83 — was pinned: projects_due_picks_new_then_only_advanced (no test by that name; #81 sweep)
  Scenario: the scheduler picks only workspaces with genuinely new sessions
    Given a warm daemon with several indexed workspaces
    And some workspaces have sessions newer than the persisted watermark
    And others have none
    When the analyzer tick runs
    Then only the workspaces with new sessions are due
    And the unchanged workspaces are not re-analyzed

  # gap: sensei-core#83 — was pinned: due_project_enqueues_analyze_and_doc_drift (no test by that name; #81 sweep)
  Scenario: a due workspace enqueues its analysis work
    Given a workspace that is due
    When the tick resolves it
    Then an AnalyzeProject task is enqueued
    And a doc-drift scan is enqueued for it

  # pinned: watermark_survives_serialize_roundtrip
  Scenario: the watermark survives a daemon restart
    Given a persisted per-workspace watermark
    When the daemon restarts and the watermark is restored
    Then only workspaces newer than the restored watermark are due

  # pinned: deserialize_watermark_tolerates_garbage
  Scenario: a corrupted watermark entry is dropped, not fatal
    Given a watermark row that fails to parse
    When it is read back at boot
    Then the entry is rejected without failing the daemon

  # pinned: full_refresh_due_when_never_run_or_interval_elapsed
  Scenario: the daily full refresh fires only on an elapsed interval
    Given the last full refresh is older than the interval
    When the tick evaluates
    Then a full refresh is due for every workspace

  # pinned: global_passes_classify_before_aggregate_tool_insights
  Scenario: global passes classify before aggregate tool insights run
    Given a fresh full-refresh window
    When the global passes are ordered
    Then classification completes before aggregate tool insights

  # gap: sensei-core#83 — was pinned: analyze_project_enriches_sessions_and_writes_turns (no test by that name; #81 sweep)
  Scenario: enrichment writes turns and stamps the session atomically
    Given a session that has not been analyzed
    When analyze_project enriches it
    Then its turns are written
    And it is stamped analyzed with ftr and corrections

  # pinned: clean_session_is_completed_first_try
  Scenario: a clean first-try session resolves to FTR-true
    Given a session whose follow-up contains no correction signal
    When the outcome is derived
    Then ftr is true

  # pinned: correction_prompt_drops_ftr_and_marks_corrected
  Scenario: a correction prompt drops FTR and marks the session corrected
    Given a session with a correction in the follow-up
    When the outcome is derived
    Then ftr is false
    And the session is marked corrected

  # pinned: empty_stream_yields_no_metrics
  Scenario: no new activity yields no tick work
    Given no new sessions since the watermark
    When the tick runs
    Then no metrics or signals are written

  # pinned: derive_signals_flags_churn_corrections_and_principles
  Scenario: signal derivation is scoped to the affected folders
    Given an enriched session touching one folder
    When derive_signals runs
    Then only the affected folder's signals are derived
    And pattern rows do not grow unbounded

  # pinned: no_end_no_signal_is_incomplete_not_abandoned
  Scenario: a session without an end signal is incomplete, not abandoned
    Given a session with no terminal event
    When the abandonment pass runs
    Then it is recorded as incomplete
    And never as abandoned

  # pinned: resumed_session_is_never_abandoned
  Scenario: a resumed session is never abandoned
    Given a session that resumes later
    When the abandonment pass runs
    Then it is not flagged abandoned

  # pinned: idle_gap_splits_segments_and_excludes_idle_from_duration
  Scenario: long idle gaps split segments and are excluded from duration
    Given a transcript with a long idle gap
    When segments are derived
    Then the idle time is excluded from active duration

  # pinned: detect_communities_marks_indexing_folder_indexed
  Scenario: community detection runs on the daily full refresh
    Given an indexing folder that is due
    When the community pass runs
    Then communities are assigned deterministically
    And the folder is marked indexed

  # pinned: recommends_clear_winner
  Scenario: a model-preference insight surfaces a clear winner
    Given two models with enough qualifying sessions
    When model insight is derived
    Then a clear-winner recommendation is emitted for the workspace

  # gap: M7
  Scenario: the low-signal chip notes thin workspaces instead of guessing
    Given a workspace whose sessions are sparse
    When the insight surface renders
    Then a low-signal note is shown with the real session count
    And no fabricated "low FTR" is implied

  # gap: M7
  Scenario: a per-model FTR decision aid is available
    Given per-model session aggregates
    When the user inspects a model
    Then an FTR-with-confidence decision aid is rendered
Feature: Session facet pass — the B1 writer inside the gated analyzer

  # pinned: a_grounded_facet_output_populates_the_draft
  Scenario: a grounded facet reading populates scalars and both tag multisets
    Given a session judged by the process analyzer with facet output
    When the output is parsed and grounded
    Then underlying_goal, goal_outcome, primary_success and friction_detail
      carry the model's reading
    And goal and friction tags carry their weights
    And evidence rows land under signals underlying_goal, primary_success,
      goal:<value> and friction:<value>

  # pinned: an_ungrounded_goal_drops_goal_and_outcome
  Scenario: an ungrounded underlying goal drops the goal and its outcome
    Given a facet reading whose goal evidence cites no real turn
    When it is grounded
    Then no facet record is written for the session (D5)
    And its outcome is dropped with it, never stored ungrounded

  # pinned: tags_outside_the_vocabulary_and_ungrounded_tags_are_dropped
  Scenario: invented or ungrounded tags never reach the store
    Given friction tags outside the closed vocabulary, and tags whose
      evidence cites no real turn
    When they are grounded
    Then both are dropped
    And grounded in-vocabulary tags survive

  # pinned: tag_weights_clamp_into_range
  Scenario: tag weights clamp to the documented 1..=3 range
    Given a tag weighted 9 and a tag with no weight
    When they are parsed
    Then the first stores 3 and the second stores 1

  # pinned: an_ungrounded_primary_success_stores_empty
  Scenario: an ungrounded primary success stores empty, not the claim
    Given success text whose evidence cites no real turn
    When it is grounded
    Then primary_success stores "" and no evidence row is kept for it

  # pinned: the_prompt_offers_every_facet_vocabulary_value
  Scenario: the prompt offers exactly the closed vocabularies
    Given the analyzer system prompt
    When every goal-outcome, goal-tag and friction-tag value is checked
      against it
    Then each is offered to the model verbatim
    And no value the DB enums reject is ever suggested

  # pinned: session_facets_roundtrip_replace_tags_and_preserve_stage
  Scenario: facets persist by upsert, tags rewritten in place, stage preserved
    Given a session with an inferred stage already recorded
    When its facet draft is saved
    Then the scalar facets and both tag multisets read back
    And the stage and its source are untouched by the facets write
    When a revised draft is saved
    Then old tags are gone (rewritten in place) and scalars updated

  # pinned: a_grounded_skill_facet_call_is_stored_with_facet_signal_evidence
  Scenario: a grounded skill facet call is stored with facet-id evidence
    Given an analyzer reading with skill facet calls, each quoting real turns
    When it is parsed and grounded
    Then props.process.facets carries one level call per evidenced facet
    And each call's evidence rows land under its facet id as the signal

  # pinned: ungrounded_and_unknown_skill_calls_are_dropped
  Scenario: ungrounded and unknown skill calls never store
    Given a facet call citing no real turn, a call for an invented facet,
      and a call at an invented level
    When they are grounded
    Then none of them is stored
    And no evidence row is kept for any of them

  # pinned: duplicate_skill_calls_keep_the_first_grounded
  Scenario: at most one level call per facet per episode
    Given two grounded calls for the same facet at different levels
    When they are parsed
    Then the first call wins and the second is dropped

  # pinned: the_prompt_offers_every_skill_facet_and_level
  Scenario: the prompt offers exactly the facet catalogue and levels
    Given the analyzer system prompt
    When every F01-F17 id, name and L1-L3 level is checked against it
    Then each is offered verbatim
    And the prompt instructs: omit unevidenced facets entirely

  # pinned: deterministic_signals_sum_tokens_with_coverage
  Scenario: deterministic token signals sum split fields with coverage counts
    Given turns carrying partial token facts (some turns with none)
    When the deterministic signals are computed
    Then input, output, cache_read and cache_write sum separately
      (never folded into one input total)
    And turns_with_token_data and turns_total say how much of the episode
      the sums actually cover
    And sidechain turns are counted separately

  # pinned: measured_facts_block_states_counts_are_deterministic
  Scenario: the model is handed measured facts it must trust over estimates
    Given the deterministic signals for a session
    When the analyzer prompt is built
    Then a Measured facts block carries the counts
    And the block states they are computed deterministically from the
      transcript
    And the stored judgments carry the same block under deterministic,
      including for too-short (all-N/A) sessions

  # pinned: level_needs_three_episodes_spanning_two_weeks
  Scenario: one-off brilliance does not set a level
    Given three episodes evidencing L2 for a facet inside one ISO week
    When the person profile is aggregated
    Then the facet level is null (not evidenced at any level)
    And the badge reads thin (evidenced, unqualified), never none

  # pinned: level_qualifies_with_three_episodes_across_two_weeks
  # pinned: higher_level_needs_its_own_three
  Scenario: a level is the highest with three episodes over two weeks
    Given qualifying episodes at mixed levels across two or more weeks
    When the profile is aggregated
    Then each level needs its own three qualifying episodes
    And the highest qualifying level is the person's level

  # pinned: badge_and_window_boundaries
  Scenario: coverage badges and the 90-day window bound every score
    Given episodes older than 45 days (stale) and older than 90 (out)
    When the profile is aggregated
    Then out-of-window episodes do not count
    And stale evidence caps the badge at thin
    And recency_days reports the latest qualifying episode's age

  # pinned: every_facet_is_emitted_and_unobserved_reads_none
  # pinned: opportunity_note_names_offered_stages_and_censoring
  # pinned: friction_top_ranks_by_count_then_tag
  # pinned: the_export_carries_refs_never_prose
  # pinned: episode_from_parts_drops_unknown_facets_and_levels
  Scenario: the export is complete, censored-aware and prose-free
    Given scored episodes with facet calls, stages and friction tags
    When the profile is built and serialized
    Then all seventeen facets appear, unobserved ones as none
    And each facet carries an opportunity note naming offered stages
    And friction_top ranks by episode count then tag
    And evidence holds session refs only — no transcript prose
    And uncalibrated facets say so plainly

  # pinned: skill_episodes_reads_scored_sessions_with_facets_stage_and_friction
  Scenario: only scored sessions are episodes
    Given a workspace with one scored and one unscored session
    When its skill episodes are read
    Then only the scored session returns
    And it carries its facet calls, lifecycle stage and friction tags

  # pinned: person_profile_roundtrips_and_sync_gate_follows_sharing_stance
  Scenario: derived profile rows persist locally but sync only at derived sharing
    Given a person with no stance set (private by default)
    When a profile is derived and saved
    Then the row reads back per (subject, workspace)
    And re-derivation replaces it in place
    And sync stays refused below sharing=derived
    And sync is allowed once the stance resolves to derived
    And the stored row carries levels, badges and refs — never prose
