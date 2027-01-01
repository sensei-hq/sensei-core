Feature: Mentor guidance — skill facets become one concrete fix

  # Defines done for sensei#85 (surface) and sensei-core#46 (engine).
  # The module had zero scenarios before 2026-12-31 (gap report §1).
  # Everything here is # gap: until the facet writer and the mentor
  # surface exist; the scenarios are the contract both are built against.

  # gap: sensei-core#46
  Scenario: a completed session produces capture-ready skill facets
    Given a coding session has just completed in a sensei workspace
    When the session is analyzed for skill signals
    Then each observed skill behaviour is recorded as a facet
    And every facet carries the evidence (file, symbol, or turn) that produced it

  # gap: sensei-core#46
  Scenario: facets without evidence are not recorded
    Given an analyzer pass is about to record a facet
    But no concrete evidence supports it
    Then the facet is dropped, not recorded speculatively
    And the drop is counted in the analyzer's honesty metrics

  # gap: sensei-core#46
  Scenario: repeated evidence strengthens a facet; contradicting evidence retires it
    Given a facet recorded from one session
    When later sessions contradict it
    Then the facet's confidence falls and it stops seeding guidance
    And when later sessions confirm it, confidence rises correspondingly

  # gap: sensei#85
  Scenario: the mentor speaks from the judgement profile, one fix at a time
    Given a user with an established judgement profile in a workspace
    When the mentor surface is opened after a session
    Then it offers exactly one concrete next fix, tied to the strongest facet
    And it names the evidence behind the suggestion
    And it does not dump a report of every facet at once

  # gap: sensei#85
  Scenario: no profile yet means elicitation, not silence and not fake guidance
    Given a user with no judgement profile
    When the mentor surface is opened
    Then it offers the short elicitation that builds the profile
    And it shows no guidance dressed as personalized advice
    And declining elicitation is respected silently thereafter

  # gap: sensei#85
  Scenario: feedback closes the loop on a suggestion
    Given the mentor offered a concrete fix
    When the user accepts, dismisses, or marks it wrong
    Then the outcome is recorded against the facet that produced it
    And the next suggestion reflects that outcome
    And a dismissed suggestion for the same evidence is not re-offered

  # gap: sensei#85
  Scenario: guidance respects the release toggle when the mentor gate is off
    Given the mentor module is gated off for this release
    When the user opens the learnings area
    Then no mentor surface, prompt, or badge hole is rendered
    And re-enabling the gate restores the surface without data loss

  # gap: sensei-core#46
  Scenario: facets are per-user; one user's profile never seeds another's guidance
    Given users A and B share one machine at different times
    When B opens the mentor surface
    Then guidance derives only from B's facets and feedback
    And A's profile, plan, and history are invisible to B's surface
