# Proposal: add-schema-v3-fields (core #20)

## Why

dbd SchemaModel v3 added fields core's mirror structs never
picked up, so schema detail dbd reports is dropped at import:
the declaring `module` (workspace designs), table CHECK
constraints, a column's `identity` / `generated` expression,
and a partial index's `predicate`. Burndown #258 named the
gap; core #20 left the target unpinned. The pin is now
verified against the pinned dbd source (design.md).

## What Changes

Carry all five fields through core's schema facts and persist
them in both stores (sensei local + dojo shared graph):
`SchemaFact.module` + `SchemaFact.checks` (new `SchemaCheck`),
`SchemaColumn.identity` / `generated`, `SchemaIndex.predicate`
— populated by the dbd importer, defaulted empty by the EF
derivation, written by both persist paths, read back by the
schema model payload. DDL gains the matching columns and a
checks table in both schemas (full-file DDL via dbd).
