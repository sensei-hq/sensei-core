Feature: Health probe contract — bounded cost, honest freshness

  # Component/state behaviour for the daemon /health cache (sensei#134):
  # the probe runs real checkers (including subprocess version probes), so
  # its cost is bounded by caching, and freshness is defined by a TTL —
  # never by serving stale results as if just measured. The cache and its
  # checker live sensei-side; pins resolve against the sibling checkout
  # (sensei#143 owns sensei-side pin backfill).

  # pinned: cache_is_fresh_within_ttl_and_stale_beyond_it
  Scenario: a burst of health polls within the TTL costs one probe
    Given a health payload probed just now
    When /health is polled repeatedly inside the 2s TTL
    Then every poll serves the cached payload
    And the checkers run once for the whole burst

  # pinned: cache_is_fresh_within_ttl_and_stale_beyond_it
  Scenario: at the TTL boundary the cache is stale and the next poll re-probes
    Given a cached payload exactly TTL old
    When /health is polled
    Then the entry is stale (fresh is strictly younger than the TTL)
    And a fresh probe replaces it before answering

  # pinned: present_binary_with_version_returns_ready_with_version_string
  Scenario: a binary version probe reports the version it measured
    Given a component binary that answers a version query
    When its checker probes it
    Then the ready verdict carries the measured version string

  # gap: sensei#143 — successful version probes are cached in the checker
  # (subprocess cost paid once per binary+args), failures re-run next time
  # so a transient miss cannot stick. Behaviour exists; no pin yet.
  Scenario: successful version probes are cached, failed probes re-run
    Given a binary whose version probe succeeded once
    When the checker runs again for the same binary and arguments
    Then the cached version answers without spawning the subprocess
    Given a binary whose probe just failed
    When the checker runs again
    Then the probe re-runs (a transient failure never sticks)
