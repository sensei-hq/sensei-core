set search_path to sensei, extensions;

create table if not exists production_incidents (
  id             uuid        primary key default gen_random_uuid()
, workspace_id   uuid        not null references sensei.workspaces(id) on delete cascade
, deployment_id  uuid        not null
, title          text        not null default ''
, blocking       boolean     not null default false
, opened_at      timestamptz not null default now()
, restored_at    timestamptz
, created_at     timestamptz not null default now()
);

create index if not exists production_incidents_workspace_idx
    on production_incidents(workspace_id, opened_at desc);

comment on table production_incidents is
'Production incidents linked to deployments (D-2, sensei-core#109). An incident marks its deployment failed for change-failure-rate; restored_at drives time-to-restore. deployment_id is a plain uuid (deployments land with #108) — no FK until that table exists.';

comment on column production_incidents.blocking
     is 'True while this incident holds releases at the gate (open + blocking).';
