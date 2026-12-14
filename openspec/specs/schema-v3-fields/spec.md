# schema-v3-fields Specification

## Purpose

Core schema facts mirror dbd SchemaModel v3 field-for-field:
declaring module, table CHECK constraints, column identity and
generated expressions, and index predicates persist in both
stores (core #20).

## Requirements

### Requirement: v3 fields persist

Core's schema facts SHALL carry dbd v3's additive fields —
declaring `module`, table `checks`, column `identity` and
`generated`, and index `predicate` — from the dbd importer
through both persist stores to the schema model payload.
Producers that do not report a field (EF derivation) SHALL
leave it empty, never invent a value. A fact written to
either store SHALL read back with those values intact,
replaced together with its entity node.

#### Scenario: dbd import carries v3 fields

- **WHEN** the importer reads a dbd table declaring a module,
  a CHECK constraint, an identity column, a generated column,
  and a partial index
- **THEN** the SchemaFact carries all five values verbatim

#### Scenario: persist roundtrip

- **WHEN** a fact with v3 fields is written and read back from
  the sensei store
- **THEN** module, checks, identity, generated, and predicate
  values are unchanged
