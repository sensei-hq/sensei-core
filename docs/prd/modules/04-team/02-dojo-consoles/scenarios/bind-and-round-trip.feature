Feature: Dojo bind — a workspace joins the dōjō and round-trips its governance

  # Core bind state (sensei-core#49, closed core-side): the store carries
  # workspaces.dojo_id (bind/unbind/get/list), the engine owns the
  # user-confirmed write (bind_workspace) and the never-writing suggestion
  # inference (suggest_binding over routing::infer_binding). Pack adoption
  # happens at stack detection/sync, not inside bind. The daemon endpoint,
  # confirm-chip UI and second-machine echo are sensei#145. Atlas is
  # retired (replaced by Code map); no Atlas surface is specified here.

  # pinned: infer_binding_matches_owner_to_membership_org
  # pinned: infer_binding_returns_none_when_no_membership_covers_the_owner
  Scenario: a suggestion exists only for an unbound workspace with a covered owner
    Given an unbound workspace whose git-remote owner a membership covers
    When binding is inferred
    Then a suggestion names that membership and the matched slug
    And an already-bound workspace, or an owner no membership covers,
      infers nothing
    # Rendering the chip once, and honouring decline, is sensei#145.

  # pinned: dojo_membership_crud_and_workspace_binding_roundtrip
  Scenario: binding writes dojo_id and unbinding clears it
    Given a workspace and a registered membership
    When the workspace is bound
    Then workspaces.dojo_id names the membership
    And the membership's bound-workspaces list contains the workspace
    When the workspace is unbound
    Then dojo_id is null again and the bound list no longer contains it

  # pinned: dojo_membership_crud_and_workspace_binding_roundtrip
  # pinned: a_detected_stack_adopts_its_pack_at_the_repository
  Scenario: a bound stack workspace adopts its pack and reads it back
    Given a workspace in a dōjō stack, bound to its membership
    When the stack is detected (and at the next sync)
    Then the stack's pack is adopted at the repository
    And the adopted governance reads back from the daemon
    # Identical echo in app and CLI on a second machine is sensei#145.

  # pinned: pack_edit_surfaces_as_pending_update_until_readopted
  # pinned: same_title_divergent_content_is_a_surfaced_conflict_not_silent
  Scenario: a governance edit round-trips dojo -> workspace -> dojo
    Given a bound workspace with an adopted pack
    When an editor changes a checker rule at the dōjō
    Then the workspace's next sync reflects the change
    And the effective rule shown in the workspace matches the dōjō's
    And a conflicting local edit is surfaced as conflict, never silently won

  # pinned: dojo_membership_crud_and_workspace_binding_roundtrip
  Scenario: binding is per-workspace; unbinding one leaves siblings bound
    Given two workspaces bound to (or offered) the same membership
    When only the first is bound, then unbound
    Then the second's binding is untouched throughout
    And binding state is read back per workspace, never inherited

  # pinned: dojo_membership_crud_and_workspace_binding_roundtrip
  Scenario: bind state survives restart because it is a database row
    Given a bound and an unbound workspace
    When the daemon restarts (state re-read from the store)
    Then each workspace's binding reads back as it was
    And neither is silently bound or unbound by the restart
