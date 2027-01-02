Feature: Release toggles — the manifest state contract

  # Component/state behaviour for the signed release-toggle manifest
  # (foundation::toggles) and its daemon-side holder (engine ToggleState).
  # The contract previously lived in module doc-comments; #135 happened
  # because "no manifest file" was never a specified state. File states:
  # missing / unreadable / valid / tampered / corrupt, crossed with the
  # last-good sidecar. Layers: manifest < pushed overrides < local.

  # pinned: sign_then_verify_round_trips
  Scenario: a valid signed manifest verifies and boots its states
    Given a manifest signed with the release key
    When it is verified against the release public key
    Then verification succeeds and the manifest's module states apply
    And the verified bytes are kept as the last-good sidecar

  # pinned: missing_manifest_uses_embedded_v1_defaults
  Scenario: no manifest file boots the embedded v1 defaults, never all-on
    Given no toggles file exists beside the binary (dev build, tarball)
    When the daemon loads toggle state
    Then the embedded v1 module states apply (on modules on, off modules off)
    And the fallback is logged loudly
    And no module becomes reachable merely because the file is absent

  # pinned: tampered_manifest_falls_back_to_last_good
  Scenario: a tampered manifest never takes effect; last-good wins
    Given a previously verified manifest on disk with its sidecar
    When the manifest file is edited without re-signing
    Then verification fails and the edited states do NOT apply
    And the last verified states stay in effect

  # pinned: corrupt_manifest_with_no_last_good_is_all_off
  Scenario: corrupt manifest with no sidecar fails closed to all-off
    Given a manifest file that does not parse
    And no verifiable last-good sidecar exists
    When toggle state loads
    Then every module reads off
    And the failure is logged loudly

  # gap: sensei-core#86 — the unreadable (non-NotFound) arm of load() has
  # no test; behaviour exists (last-good-or-off) but is unpinned.
  Scenario: an unreadable manifest file falls back like an invalid one
    Given a manifest file that exists but cannot be read (permissions)
    When toggle state loads
    Then the last verified states apply if a sidecar exists
    And otherwise every module reads off

  # pinned: unknown_module_and_unknown_state_read_as_off
  Scenario: unknown modules and unknown states read as off
    Given a verified manifest
    When a module not in the manifest is queried
    Then it reads off
    And a module whose state is not exactly "on" also reads off

  # pinned: tampered_manifest_fails_verification
  # pinned: wrong_key_fails_verification
  Scenario: verification failures are errors the caller must fail closed on
    Given a signed manifest whose contents were edited after signing
    When it is verified
    Then verification fails (bad signature)
    And verification against the wrong key also fails

  # pinned: v1_source_carries_the_v1_module_states
  Scenario: the embedded v1 payload is pinned state-for-state
    Given the compiled-in v1 manifest source
    When it is parsed
    Then its release id and every module state match the spec's module map
    And a silent default flip fails the build

  # pinned: overrides_vector_verifies_and_applies
  # pinned: applied_overrides_merge_over_manifest
  Scenario: verified pushed overrides merge over manifest states
    Given a valid signed overrides vector for some modules
    When it is applied
    Then listed modules take the override state
    And unlisted modules keep their manifest state

  # pinned: expired_overrides_are_ignored
  # pinned: tampered_overrides_fail
  # pinned: unsorted_wire_order_still_verifies
  Scenario: pushed overrides expire, tamper fails, wire order is canonicalised
    Given an expired overrides vector
    Then it is ignored entirely
    Given a tampered overrides vector
    Then it fails verification and applies nothing
    Given a valid vector whose wire order is not sorted
    Then it still verifies (canonical form is reconstructed)

  # pinned: local_override_wins_and_is_reported
  Scenario: an explicit local override wins over manifest and push-down
    Given manifest and pushed states for a module
    When the user sets a local override for it
    Then the local state is the effective one
    And the override is reported in the effective payload

  # pinned: local_override_ignores_unknown_ids_and_bad_states
  Scenario: local overrides with unknown ids or bad states are ignored per-entry
    Given local overrides naming an unknown module or a non on/off state
    When they are applied
    Then those entries are skipped
    And valid entries in the same set still apply

  # pinned: local_override_rejects_bad_json_whole
  Scenario: malformed local override JSON is rejected whole
    Given local override JSON that does not parse
    When it is loaded
    Then no local override applies (no partial application)

  # pinned: local_layer_survives_a_later_push_down
  Scenario: the local layer is re-applied over every later push-down
    Given an explicit local override
    When a new pushed overrides vector arrives and applies
    Then the local choice still wins afterwards

  # pinned: restore_applies_pushed_then_local_with_expiry_honored
  # pinned: restore_ignores_expired_pushed_and_bad_local
  Scenario: restore replays pushed then local, honouring expiry
    Given persisted pushed and local layers from a previous boot
    When toggle state is restored
    Then unexpired pushed state applies first, local on top
    And expired pushed state and malformed local state are ignored

  # pinned: restore_rejects_a_blob_filed_under_the_wrong_tenant
  Scenario: a blob filed under the wrong tenant is rejected on restore
    Given a persisted overrides blob belonging to another tenant
    When restore considers it
    Then it is rejected, not applied

  # pinned: effective_payload_carries_states_and_local_overrides
  Scenario: the effective payload reports states plus local overrides
    Given manifest, pushed and local layers in effect
    When the effective payload is produced
    Then it carries the effective per-module states
    And it lists the local overrides that shaped them

  # pinned: guard_passes_on_module_and_ungated_paths
  # pinned: guard_denial_carries_no_upgrade_hint_for_an_unpaid_module
  Scenario: route gating denies gated-off modules without an upgrade hint
    Given a module that is off
    When a request hits its gated route group
    Then the guard denies it, carrying no upgrade hint for the unpaid module
    And ungated paths and on-module paths pass the guard
