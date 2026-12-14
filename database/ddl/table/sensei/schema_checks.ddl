set search_path to sensei, extensions;

create table if not exists schema_checks (
  id         bigserial primary key
, node_id    uuid not null references sensei.schema_entities(node_id) on delete cascade
, name       text
, expression text not null
);

create index if not exists schema_checks_node_id_idx
    on schema_checks(node_id);

comment on table schema_checks is
'The CHECK constraints of a schema object: dbd SchemaModel v3''s
`Check {name, expression}`. `name` may be NULL: dbd reports unnamed
checks. Replaced wholesale when the object is re-indexed (#20).';
