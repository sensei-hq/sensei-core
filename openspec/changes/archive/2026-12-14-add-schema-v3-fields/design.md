# Design: add-schema-v3-fields

## The pin (verified 2026-12-14, dbd pin c282359)

dbd `crates/dbd-core/src/schema_model.rs` (v3, additive):

| dbd field | dbd struct | core mirror |
|---|---|---|
| `module: Option<String>` | `TableNode`, `EntityNode`, `EnumNode` | `SchemaFact.module` |
| `checks: Vec<Check{name, expression}>` | `TableNode` | `SchemaFact.checks: Vec<SchemaCheck>` (new) |
| `predicate: Option<String>` | `Index` | `SchemaIndex.predicate` |
| `identity: Option<String>` | `Column` | `SchemaColumn.identity` |
| `generated: Option<String>` | `Column` | `SchemaColumn.generated` |

Core mirrors today (`crates/model/.../facts.rs:1168`): `SchemaFact`
(fqn/kind/db_schema/source/naming/notes/columns/indexes/refs/
enum_values), `SchemaColumn`, `SchemaIndex` — comments already
state they rename dbd v2 structs field-for-field. The five v3
fields are simply absent; nothing in core consumes them yet.

## Producers

- `indexer/dbd_import.rs` `table_fact` + entity/enum arms: copy
  verbatim from the dbd model (the importer already defers to
  dbd spellings; unknown kinds error, values pass through).
- `engine/ef_core.rs` derivation: `module: None`, empty checks,
  `identity/generated/predicate: None`. EF reports none of these
  today; inventing values would fabricate. (EF identity columns
  are a later derivation question, not this slice.)
- Fixtures in persist/process tests: empty defaults.

## Persist (burndown says "to persist")

DDL (full-file rewrites, applied via dbd per repo rules):

- sensei: `schema_entities.module`, `schema_columns.identity/generated`,
  `schema_indexes.predicate`, new `schema_checks` table
  (node_id, name, expression) mirroring `schema_indexes` shape.
- dojo: same on `graph_schema_*` + new `graph_schema_checks`.

Writers/readers: `store/pg_store/schema_store.rs` (sensei
local write + payload read), `store/pg_store/graph_push.rs` +
`graph.rs` (dojo slice carry both ways), engine
`analysis/schema_model.rs` payload. Checks hang off the entity
node and replace with it, like indexes.

## Blast radius

Model structs (every `SchemaFact{}` construction site must
name the new fields — compiler enumerates), importer, EF
derivation, two persist paths, payload read, eight DDL files.
No API or fqn changes; identity minting untouched.

## Rejected

- Carrying checks as JSON on the entity row: the indexes
  precedent is a child table replaced with its node; checks
  match that shape and stay queryable.
- Model-only slice leaving fields unpersisted: #258's point is
  persistence; a model-only field would silently evaporate at
  the store boundary, the same loss this change fixes at import.
