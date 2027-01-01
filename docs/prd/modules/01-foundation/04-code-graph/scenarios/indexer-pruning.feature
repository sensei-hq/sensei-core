Feature: Indexer pruning — what the scan refuses to index, and what it removes

  # Defines done for sensei-core#52. Zero scenarios before 2026-12-31
  # (gap report §1). Pruning is two-sided: exclusion at scan time and
  # removal of already-indexed state when scope changes.

  # gap: sensei-core#52
  Scenario: excluded paths are never walked
    Given a workspace with an exclude entry for its build output directory
    When a scan runs
    Then no node is created for any file under the excluded path
    And the scan reports the path as excluded, not as unreadable

  # gap: sensei-core#52
  Scenario: ignore files are respected by default and overridable explicitly
    Given a repo whose .gitignore excludes generated sources
    When a scan runs with defaults
    Then generated sources produce no nodes
    When the user explicitly includes the path
    Then they are indexed, and the override is recorded on the scan

  # gap: sensei-core#52
  Scenario: narrowing scope prunes scan state without orphaning edges
    Given a workspace fully indexed, including directory D
    When the user excludes D and a rescan runs
    Then D's nodes, files, and edges are removed in foreign-key-safe order
    And no edge in the remaining graph references a pruned node
    And community assignment of surviving nodes is unchanged

  # gap: sensei-core#52
  Scenario: widening scope indexes the newly included tree incrementally
    Given a workspace indexed with directory D excluded
    When the user removes the exclusion and a rescan runs
    Then only D's files are parsed and indexed
    And previously indexed files keep their parse state

  # gap: sensei-core#52
  Scenario: a linked worktree root is pruned as a root, not file by file
    Given a scan root that is a linked worktree of another scanned repo
    When pruning runs for that root
    Then its scan state is removed as one root-scoped operation
    And the main checkout's graph is untouched

  # gap: sensei-core#52
  Scenario: pruning is idempotent and reported
    Given pruning has already removed directory D
    When pruning runs again with the same scope
    Then nothing changes and no error is raised
    And the report states zero rows removed for D
