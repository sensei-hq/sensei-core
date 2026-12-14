# Design: schema-ref-resolver

## Verified current state

- `replace_schema_detail` (`crates/store/src/pg_store/schema_store.rs`)
  places a ref by INSERT...SELECT against `schema_entities` inside the
  write transaction; a miss returns an `UnplacedRef` in the result and
  the ref is otherwise gone. `schema_refs.to_node_id` is NOT NULL
  (`database/ddl/table/sensei/schema_refs.ddl`), so there is nowhere
  durable to keep it.
- `Written.unplaced_refs` is reported only (handlers `orm_schema.rs`,
  `dbd_schema.rs` log counts). No consumer pass exists (grep).
- The terminal barrier (`handlers/community.rs`) already runs
  folder-scoped housekeeping fail-open (`prune_orphan_stubs`) before
  community detection — the resolver's natural seat.
- Issue scope says "inferred-schema refs"; pending-ness is actually
  write-order, so the resolver settles every pending ref in the folder
  (stated refs benefit identically; nothing guesses).

## Shape

New table, additive only (no alteration of `schema_refs`):

```sql
create table if not exists schema_pending_refs (
  id           bigserial primary key,
  folder_id    uuid        not null references sensei.folders(id) on delete cascade,
  from_node_id uuid        not null references sensei.schema_entities(node_id) on delete cascade,
  from_column  text        not null,
  to_fqn       text        not null,
  to_column    text        not null,
  on_delete    fk_action
);
```

Plus indexes on `folder_id` and `from_node_id`, mirroring
`schema_refs.ddl` (comma-leading columns, `comment on table`, no
grants — the daemon owns the schema, as with `schema_refs`).

Store (`schema_store.rs`):

- In `replace_schema_detail`'s ref loop, a miss inserts a pending row
  in the same transaction (the `UnplacedRef` result shape is unchanged,
  so existing reporters keep their counts).
- The per-object clear loop also deletes that object's pendings, so a
  rewrite replaces rather than duplicates.
- `resolve_pending_refs(folder_id)`: INSERT INTO schema_refs SELECT
  ... JOIN schema_entities on fqn within the folder; DELETE the
  pendings it placed; return `(resolved_count, remaining)`.

Engine: `handlers/community.rs` calls the resolver beside
`prune_orphan_stubs`, fail-open with warn/info logging in the same
voice. A resolver failure must not fail the folder (housekeeping, not
detection).

## Depth review

- Observable acceptance: pending row exists after an out-of-order
  write; after the barrier, a `schema_refs` row joins the two objects
  and pending is empty; a ref to a never-described target stays
  pending (reported, not invented).
- Baselines measured: grep shows zero resolver/pending consumers
  today; `schema_refs` DDL NOT NULL verified above.
- Mutations that must break the new tests: removing the pending
  INSERT (ref lost again); removing the folder predicate in the
  resolver join (cross-folder placement — the never-described-target
  assertion and a second-folder fixture catch it); removing the
  clear-loop delete (duplicate pendings on re-scan — idempotency
  assertion catches it).
- Blast radius: one additive table; one insert branch in an existing
  loop; one fail-open call at the barrier. No DDL change to existing
  tables; existing DBs gain the table on apply (`create table if not
  exists`).
- Risks: dbd snapshot at release regenerates `design.yaml` (add the
  table there too if the snapshot gate compares); duplicate refs if a
  scan rewrites an object between pending insert and resolution —
  the clear loop plus folder-scoped delete keep the set exact.
- Rollback: revert the commits; the pending table is inert without
  the resolver, and `schema_refs` is untouched.
