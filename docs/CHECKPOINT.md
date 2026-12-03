# CHECKPOINT — develop 2e8eef11e (2026-12-03)

**Slice 2 #588 LANDED** — member-of-imported-type rung mints
lib· from imports; floor builds the production world; parser
ratchet 47% (measured 49.16%, whole repo). Soundness join:
0 fp diffs attributable to the rung. Lane removed.

Develop also carries: relay S4 crates, published views (+DDL
fix), toggle-manifest move. Relay split in flight; main bare.

Next: slice 3 (receiver closures: bound-to-call external
returns, chains) per A/B verdict.
Open: ts-driver floor cells (decision); #591 DDL fixed
upstream by relay, awaiting their close.

Known-broken: 1 ownership test red-on-develop (relay S4a
crate, pre-existing, proven on base). test-db env-blocked.
