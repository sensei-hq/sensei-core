set search_path to dojo, extensions;

-- The CHECK constraints of a schema node of a repository's shared graph
-- (#20), carried on the node in its slice; replaced with it.
create table if not exists graph_schema_checks (
  id            bigserial   primary key
, node_id       uuid        not null references dojo.graph_nodes(id) on delete cascade
, tenant_id     uuid        not null references dojo.tenants(id) on delete cascade
, repository_id uuid        not null references dojo.repositories(id) on delete cascade
, name          text
, expression    text
);

create index if not exists graph_schema_checks_node on graph_schema_checks(node_id);

comment on table graph_schema_checks is
'CHECK constraints of a schema node in a repository''s shared graph (#20). Written only by dojo.file_graph_slices.';
