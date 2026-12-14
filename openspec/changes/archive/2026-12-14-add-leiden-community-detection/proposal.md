# Proposal: add-leiden-community-detection (core #16)

## Why

Community detection runs unweighted label propagation
(`crates/engine/src/tasks/code_index/community.rs:278`): 20
iterations of "adopt the most common neighbour label". It has no
quality objective, so dense cores collapse into giant communities
(the #149 measurement in the burndown audit: >50-file communities
holding 22,484 nodes in this repository's folder). The burndown
left an explicit decision open: Leiden/Louvain (recommended) or
hierarchy grouping.

## Decision (user, 2026-12-13, structured ask)

Leiden. Louvain can leave communities internally disconnected;
hierarchy grouping was the fallback and is not taken.

## What Changes

Replace `label_propagation` with an in-house deterministic Leiden
(leiden algorithm: local moving, refinement, aggregation)
optimising modularity over a weighted, deduplicated adjacency.
No new crate: the tree pins dependencies strictly, and D4
invariant 2 (identical tree -> identical communities) needs
tie-breaking under our control, which a seeded library does not
guarantee.

Everything around the algorithm stays: natural-key node order,
`parent_id` containment edges, the D4.4 singleton->file fold,
deterministic community ids 1..k by minimum member, god-node
ranking from adjacency, and the single-transaction replace.
