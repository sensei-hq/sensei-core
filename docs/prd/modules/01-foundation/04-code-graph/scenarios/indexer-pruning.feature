Feature: Indexer pruning — what the scan refuses to walk, and what it removes

  # Walk-time pruning landed with sensei-core#52: one owner list in
  # scan_logic (PRUNE_DIRS_ANY_DEPTH + PRUNE_DIRS_GENERIC), derived into
  # repo::default_prunes and the watcher; generic names (bin/obj/out) are
  # exempt under src/ and when holding a checkout. `vendor/` is NOT pruned:
  # the linguist-vendored classification contract governs it (recorded with
  # a skip reason, never vanished). Apply-to-existing-state (#87) landed
  # core-side: delete_scan_state_under / prune_excluded_subtree in the
  # store; daemon trigger wiring is sensei-side (tracked there).

  # pinned: expanded_build_dirs_are_pruned_from_a_repo_scan
  # pinned: a_checkout_inside_an_expanded_build_dir_is_not_discovered
  Scenario: excluded paths are never walked
    Given a workspace with build/output directories at several depths
      (.next, .venv, coverage, bin, obj, ...)
    When a repo scan and a root discovery run
    Then no file is emitted from any pruned directory
    And no checkout inside a pruned directory is discovered
    And the scan reports the path as excluded, not as unreadable

  # pinned: root_discovery_does_not_honour_gitignore
  Scenario: root discovery ignores .gitignore; the built-in list covers build output
    Given a repo whose .gitignore excludes an inner checkout's path
    When root discovery runs
    Then the inner checkout is still discovered — an outer repo's ignore
      rules are not a statement about inner checkouts (settled rule)
    And build/output trees are pruned by the built-in list instead
    And user watch-root exclusions stack on top of the built-in list
    And inside one repository, its own .gitignore IS honoured by the scan

  # pinned: process_file_skips_a_pruned_path_that_has_no_files_row
  Scenario: a direct process task on a pruned path skips, never hard-errors
    Given a pruned path (bin/gen.rs) with no files row, as the scan leaves it
    When a ProcessFile task for it runs anyway (stale watcher event, direct task)
    Then it returns Ok(0) — skipped, debug-logged
    And the folder is not marked failed
    And src/bin entry points (row present, src-exempt) still index

  # pinned: delete_scan_state_under_prunes_subtree_keeps_siblings_and_community
  # pinned: prune_excluded_subtree_prunes_inside_the_containing_folder_only
  Scenario: narrowing scope prunes scan state without orphaning edges
    Given a workspace fully indexed, including directory D
    When the user excludes D and a rescan runs
    Then D's nodes, files, and edges are removed in foreign-key-safe order
    And no edge in the remaining graph references a pruned node
    And community assignment of surviving nodes is unchanged

  # pinned: prune_excluded_subtree_prunes_inside_the_containing_folder_only
  Scenario: widening scope indexes the newly included tree incrementally
    Given a workspace indexed with directory D excluded
    When the user removes the exclusion and a rescan runs
    Then only D's files are parsed and indexed
    And previously indexed files keep their parse state

  # pinned: delete_scan_state_succeeds_when_a_node_references_the_file
  Scenario: a linked worktree root is pruned as a root, not file by file
    Given a scan root that is a linked worktree of another scanned repo
    When pruning runs for that root
    Then its scan state is removed as one root-scoped operation
    And the main checkout's graph is untouched

  # pinned: delete_scan_state_under_prunes_subtree_keeps_siblings_and_community
  Scenario: pruning is idempotent and reported
    Given pruning has already removed directory D
    When pruning runs again with the same scope
    Then nothing changes and no error is raised
    And the report states zero rows removed for D
