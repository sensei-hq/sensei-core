# Proposal: schema-ref-resolver (core #29)

## Why

A schema reference whose target object is not yet in the store at write
time is reported (`UnplacedRef`, persist `Written.unplaced_refs`) and
then dropped — `schema_refs.to_node_id` is `NOT NULL`, so the reference
has no durable home and no later pass can settle it. Write order, not
correctness, decides whether an inferred FK (ORM-derived, dbd-imported
or SQL-walked) ever becomes a row.

## What

1. New additive table `sensei.schema_pending_refs` holding every ref
   that could not be placed at write time, folder-scoped.
2. `replace_schema_detail` records pendings in the same transaction
   (and clears a rewritten object's pendings with its refs, so a
   re-scan cannot duplicate them).
3. A post-scan resolver at the terminal barrier (beside
   `prune_orphan_stubs`, fail-open housekeeping) inserts pending refs
   whose target FQN now exists in the same folder, deletes them, and
   logs what remains unplaced. It never guesses and never crosses
   folders.

## Acceptance

A fixture repo whose FK file is processed before the file describing
its target ends with a real `schema_refs` row after the terminal
barrier, proven by a test through `process_file` + the barrier.
