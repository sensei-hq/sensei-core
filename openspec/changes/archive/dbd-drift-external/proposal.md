# Proposal: dbd-drift-external (core #27)

## Why

`dbd reconcile` misses function-body drift. The owner is the dbd
repo; core pins dbd (v0.27.10) and its DDL pipeline depends on
reconcile fidelity. The 2026-10-27 baseline's instruction is
verbatim: "(file with dbd)".

## What

Verify the defect still exists in current dbd, file it precisely in
sensei-hq/dbd with file:line evidence, and close core #27 pointing
at that issue. No core code changes; the fix belongs to dbd and
arrives here via a pin bump when it lands.
