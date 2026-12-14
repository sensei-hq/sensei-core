# Tasks: add-leiden-community-detection

Baselines (2026-12-13): label propagation at
`community.rs:278`; no leiden/louvain crate in tree; callers of
`assign_labels`/`label_propagation` confined to `community.rs`.

## 1. Red tests first

- [ ] 1.1 Leiden discriminator test: two 5-cliques joined by a
  perfect matching stay two communities (label propagation
  collapses them to one — verify red against current code path
  by calling the new entry point).
- [ ] 1.2 Shape tests: triangle converges; disconnected pairs
  stay apart; isolated node singleton; determinism (run twice,
  identical labels).
- [ ] 1.3 Update the 5-node `assign_labels` fixture so the
  cross-file tie is structural, keeping the D4.4 fold assertion.

## 2. Implement

- [ ] 2.1 Weighted graph builder in `assign_labels`: dedupe
  pairs to weights, keep containment, drop self-pairs; return
  deduplicated neighbour lists for god-node ranking.
- [ ] 2.2 `leiden_communities` (local moving + refinement +
  aggregation, modularity, deterministic order/tie-breaks,
  outer cap 10).
- [ ] 2.3 Wire into `assign_labels`; delete `label_propagation`;
  update doc comments that name label propagation.

## 3. Verify

- [ ] 3.1 `cargo test -p sensei-engine community` green; full
  engine suite green; clippy + fmt clean (zero-errors policy,
  both checkpoints).
- [ ] 3.2 `make test-fast` in sensei-core green (pre-commit
  ratchet included).
- [ ] 3.3 Measured check on this repo's own index if a local DB
  is reachable: largest-community size before/after (the #149
  giant-core number). Report honestly if unreachable.

## 4. Close out

- [ ] 4.1 Tick tasks, archive change
  (`openspec archive add-leiden-community-detection --yes`),
  checkpoint both repos.
- [ ] 4.2 Close core #16 (`Closes #16` in the landing commit);
  note the Leiden decision + resolution default in the issue.
