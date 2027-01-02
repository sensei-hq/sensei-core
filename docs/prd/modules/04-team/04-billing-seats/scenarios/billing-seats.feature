Feature: Billing & Seats — tier model, metering, and billing portal (all unbuilt)

  # gap: sensei#150
  Scenario: a dōjō starts on the free tier
    Given a dōjō imported from a git integration
    Then it is on the Free plan, with no billing required

  # gap: sensei#150
  Scenario: an admin moves a dōjō to Paid in the billing page
    Given an admin of a Free dōjō at /org/[slug]/billing
    When they choose "Paid — organizations & teams"
    Then blocking targets on an organisation's private repositories, integrations and consolidated metrics unlock, and billing setup begins

  # pinned: database/tests/dojo/an_org_public_repo_syncs_with_no_decision.sql
  # pinned: database/tests/dojo/an_org_public_repo_is_not_a_members_choice.sql
  Scenario: the Free tier covers public repositories forever (D46)
    Given a Free-tier Dōjō with public/OSS repos
    When the billing check runs
    Then no invoice is generated and no payment is required

  # pinned: database/tests/dojo/an_org_private_repo_without_a_subscription_is_refused_not_subscribed.sql
  Scenario: an organisation's private repositories stay hidden until its admin or owner subscribes (D46)
    Given an organisation's Free-tier Dōjō whose member has private repos
    When the member opens the dōjō's repository list
    Then no private repository is listed or synced
    And the list says private repositories are supported on paid plans, linking to Settings › Plan & billing
    And local sensei still works in full for those repositories

  # pinned: database/tests/dojo/a_personal_private_repo_is_entitled_free.sql
  Scenario: a personal dōjō syncs its private repositories free (D46)
    Given a personal Dōjō whose owner has private repos, none opted out
    When the owner opens the dōjō's repository list
    Then the private repositories are listed and synced
    And no subscription is asked for

  # gap: sensei#150
  Scenario: the Paid tier bills per active contributor
    Given a Paid-tier Dōjō with 12 active contributors and 3 read-only members
    When the billing window closes
    Then the invoice is for 12 contributors (read-only are free)

  # gap: sensei#150
  Scenario: an active contributor is a user who authored work in the billing window
    Given a user who pushed commits in the current billing window
    When active contributors are counted
    Then that user is counted as active

  # gap: sensei#150
  Scenario: a user who only commented or reviewed is not an active contributor
    Given a user who only left code reviews in the billing window
    When active contributors are counted
    Then that user is not counted as active

  # gap: sensei#150
  Scenario: the billing portal shows plan, active count, invoices, and payment method
    Given an admin in a Paid-tier Dōjō
    When they open /org/[slug]/billing
    Then they see the plan badge, active contributor count, invoice list, and payment method

  # gap: sensei#150
  Scenario: the billing portal is admin-only
    Given a non-admin member in a Paid-tier Dōjō
    When they attempt to open /org/[slug]/billing
    Then they are denied (403 or hidden)

  # gap: sensei#150
  Scenario: invoices are generated monthly and paid via the payment processor
    Given a Paid-tier Dōjō with active contributors
    When the billing window closes
    Then an invoice is generated and charged to the payment method

  # gap: sensei#150
  Scenario: upgrade from Free to Paid works
    Given a Free-tier Dōjō
    When the admin upgrades at /org/[slug]/billing
    Then the plan changes to Paid and billing setup begins

  # gap: sensei#150
  Scenario: downgrade from Paid to Free works at window end
    Given a Paid-tier Dōjō
    When the admin downgrades at /org/[slug]/billing
    Then the plan changes to Free at the end of the current billing window

  # gap: sensei#150
  Scenario: GitHub Sponsors link is present and functional
    Given any user on the website or in the app
    When they click the Sponsors link
    Then they land on github.com/sponsors/sensei-hq

  # gap: sensei#150
  Scenario: no separate Enterprise tier exists
    Given the pricing page
    When it renders
    Then there are only two tiers (Free, Paid), SSO and audit are free, and extended audit retention and SLA are options on Paid
