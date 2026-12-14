# Design: add-leiden-community-detection

## Verified current state (2026-12-13, core develop)

- `community.rs:278` `label_propagation(adjacency, n, 20)`:
  synchronous adoption of the most frequent neighbour label,
  ties to the smallest label. No objective is computed.
- `community.rs:214` `assign_labels` builds unweighted adjacency
  from semantic pairs (`calls/imports/extends/references/
  implements`, external imports excluded by `admits_to_adjacency`)
  plus `parent_id` containment. Duplicate pairs are NOT deduped:
  `persist.rs:960` already flags that this weights modules twice.
- Dropping containment was measured and rejected
  (`community.rs:224`, #149, 2026-10-20): the giant communities
  are dense call/reference cores, not containment chains.
- Callers: `label_propagation`/`assign_labels` are used only
  inside `community.rs` (plus its tests). Public surface is
  `detect_communities_for_folder` / `enrich_community_descriptions`.
- No `leiden`/`louvain` crate exists in the workspace tree.

## Assumptions

- Asked: Leiden over Louvain/hierarchy (user, structured ask,
  2026-12-13).
- Defaulted: modularity quality function at resolution 1.0 — the
  classic Leiden objective, no new tunable. If the giant-core
  problem persists at this resolution, resolution becomes its own
  measured change, not a guess folded into this one.
- Defaulted: deterministic order everywhere (node index order,
  ties to the smallest community id). The reference algorithm
  shuffles; D4 invariant 2 forbids run-to-run variance.
- Defaulted: in-house implementation (~300 lines in
  `community.rs`). Rejected adding a leiden crate: pin
  discipline in this repo is strict and determinism is ours to
  test, not a library's to promise.

## Algorithm

Weighted undirected graph: each semantic pair and each
containment edge contributes weight 1; duplicate pairs add
weight; self-pairs dropped. `assign_labels` still returns the
plain neighbour lists (now deduplicated) so god-node degree
ranking is unchanged in shape — and no longer double-counts.

Leiden loop over the (possibly aggregated) graph:

1. Local moving: start from singletons (or the previous
   aggregation partition). Repeated passes in index order move
   each node to the neighbouring community with the best
   modularity gain over staying; strictly positive gain only,
   ties keep the current community, then smallest community id.
   Stop when a full pass moves nothing.
2. Refinement: inside each community from step 1, reset members
   to singletons and re-run restricted local moving (a node may
   only join a sub-community inside its own community). Every
   join follows an existing edge, so by induction from
   singletons each refined sub-community is connected — the
   guarantee Louvain lacks.
3. Aggregation: contract refined communities into supernodes
   (edge weights summed, self-loops kept as internal weight).
   If the aggregated partition is unchanged, stop; else repeat
   from step 1 on the smaller graph and compose labels back.

Outer cap: 10 aggregation rounds (convergence is geometric;
the cap only bounds pathological graphs).

Modularity gain uses the standard delta-Q form against
community degree sums `k_c` and total weight `m`; all arithmetic
in `f64`, all comparisons strict so equal-gain rounds terminate.

## What stays identical (D4 invariants)

- Natural-key sort (`natural_key`), total order incl. `id`.
- Containment edges stay (measured above).
- D4.4 fold after labelling: a label group of one (non-file)
  node inherits its file node's label; a lone file keeps its own
  community. Every node still carries a community_id.
- Community ids 1..k ranked by minimum member index; label and
  god-node generation untouched; one-transaction replace.

## Test consequences, named upfront

- Existing LP unit tests (`label_propagation_basic/
  disconnected/isolated_nodes`) are replaced by Leiden tests of
  the same shapes plus the discriminator LP cannot pass: two
  dense cliques joined by a matching collapse under label
  propagation but stay split under modularity Leiden.
- `an_unconnected_symbol_joins_its_file_and_a_call_joins_two_files`
  (community.rs:484) encodes LP behaviour: in its 5-node fixture
  modularity prefers splitting {f1,a,lone}|{f2,b} (Q=0.22) over
  one community (Q=0), so "a call ties two files" is false for a
  single call edge under Leiden. The D4.4 fold assertion
  (lone joins f1) is unaffected. The fixture is updated to a
  tie strong enough to hold structurally (cross pairs both
  ways), with the reason recorded in the test.
- New pins: determinism (same graph twice -> identical labels),
  weighted bridge (multi-edge tie joins where a single edge
  does not), isolated node stays singleton pre-fold.

## Blast radius / rollback

One function family in `community.rs`; no DDL, no API, no store
changes. Rollback: restore `label_propagation` (kept in git
history; the diff is confined to this file).
