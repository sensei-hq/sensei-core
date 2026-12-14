# Tasks: add-schema-v3-fields

Baselines (2026-12-14): dbd pin c282359 carries module/checks/
predicate/identity/generated; core mirrors lack all five;
pin verified in design.md.

## 1. Red tests first

- [x] 1.1 Importer: v3 fields on a dbd table ride through
  `facts_of` onto the SchemaFact (module, checks, column
  identity/generated, index predicate).
- [x] 1.2 Persist roundtrip (sensei store): written fact reads
  back with v3 fields intact.

## 2. Model + producers

- [x] 2.1 `SchemaFact.module/checks` (+ new `SchemaCheck`),
  `SchemaColumn.identity/generated`, `SchemaIndex.predicate`.
- [x] 2.2 dbd_import copies all five; ef_core + fixtures default
  empty; compiler enumerates every construction site.

## 3. Persist both stores

- [x] 3.1 DDL: sensei + dojo entities/columns/indexes gain
  columns; new checks tables both schemas. Apply via dbd.
- [x] 3.2 Writers + readers: schema_store, graph_push/graph
  slice carry, analysis payload.

## 4. Verify + close

- [x] 4.1 Affected suites green (model, indexer dbd_import,
  store schema, engine persist/ef_core/analysis), clippy -D
  warnings, fmt, make test (db apply).
- [x] 4.2 Tick, archive change, checkpoint; close core #20
  with evidence.
