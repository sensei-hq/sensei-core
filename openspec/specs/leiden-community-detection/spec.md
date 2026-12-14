# leiden-community-detection Specification

## Purpose

How a folder's code graph is partitioned into communities:
deterministic Leiden over weighted semantic plus containment
edges, with every node carrying a community (core #16).

## Requirements

### Requirement: Quality over propagation

Detection SHALL optimise modularity via Leiden over a weighted,
deduplicated adjacency of semantic edges plus `parent_id`
containment, at resolution 1.0. Leiden's refinement phase SHALL
guarantee each community is internally connected — the reason
Leiden was chosen over Louvain (core #16 decision, 2026-12-13).

#### Scenario: two dense cliques joined by a matching

- **WHEN** detection runs over two 5-cliques connected by a
  perfect matching
- **THEN** the cliques remain two distinct communities, where
  label propagation merges them into one

#### Scenario: disconnected pairs

- **WHEN** detection runs over two disconnected edges plus an
  isolated node
- **THEN** the pairs form two communities and the isolated node
  forms a singleton group before the file fold

### Requirement: Determinism

Detection SHALL be deterministic: node order is the stable
natural key, moves require strictly positive gain, ties resolve
to the smallest community id, and no randomness enters the
initiation order. An identical tree SHALL yield identical
communities and identical 1..k community ids (D4 invariant 2).

#### Scenario: repeated detection

- **WHEN** detection runs twice over an unchanged graph
- **THEN** both runs assign identical labels and identical
  1..k community ids
