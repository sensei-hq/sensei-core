Feature: C++ is scoped out of 1.0 — total absence, documented detection

  # sensei-core#91 (decided 2026-12-31, rationale in
  # docs/spec/indexer/README.md): no adapter claims .cpp/.hpp/.cc.
  # The absence must be TOTAL — a DetectionOnly entry would panic the
  # indexer (production_adapter_for_ext -> None -> v1 parse ->
  # unreachable!()). With no entry at all the router files the file as
  # unknown-type: a file node and no symbols, never a crash and never
  # invented facts from tree-sitter-c recovering over C++ syntax.

  # pinned: no_adapter_claims_a_cpp_extension
  Scenario: no adapter claims a C++ extension
    Given a .cpp, .hpp, .cc, .cxx or .hh file
    When the extension registry is asked who reads it
    Then no adapter answers
    And the file is filed as unknown-type with no symbols

  # pinned: no_adapter_claims_a_cpp_extension
  Scenario: the absence can never become a DetectionOnly panic
    Given the same absence
    When a C++ file reaches the router
    Then it does not fall into a detection-only parse
    And the indexer never panics on it
