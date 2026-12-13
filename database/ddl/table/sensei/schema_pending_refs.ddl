set search_path to sensei, extensions;

create table if not exists schema_pending_refs (
  id           bigserial primary key
, folder_id    uuid        not null references sensei.folders(id) on delete cascade
, from_node_id uuid        not null references sensei.schema_entities(node_id) on delete cascade
, from_column  text        not null
, to_fqn       text        not null
, to_column    text        not null
, on_delete    fk_action
);

create index if not exists schema_pending_refs_folder_id_idx
    on schema_pending_refs(folder_id);

create index if not exists schema_pending_refs_from_node_id_idx
    on schema_pending_refs(from_node_id);

comment on table schema_pending_refs is
'Schema references whose target object had no schema_entities row in the
folder when the referencing object was written. The post-scan resolver at
the terminal barrier places each pending row whose target FQN now exists
in the same folder into schema_refs and deletes it; rows whose targets are
never described remain here and stay reported. Cascades from the folder and
the referencing object: either deletion makes the pending line meaningless.';
