set search_path to dojo, extensions;

-- Pushed evaluation results (TG4, #114): one person's reading of one
-- target on one head, filed by the daemon through
-- dojo.target_results_file. The dōjō never computes a reading.
create table if not exists dojo.target_results (
  id                  uuid                  primary key default gen_random_uuid()
, tenant_id           uuid                  not null references dojo.tenants(id) on delete cascade
, repository_id       uuid                  not null references dojo.repositories(id) on delete cascade
, target_id           uuid                  not null references dojo.targets(id) on delete cascade
, principal_id        uuid                  not null references dojo.principals(id) on delete cascade
, subject_kind        text                  not null check (subject_kind in ('ticket','sprint'))
, subject_key         text
, head_sha            text                  not null
, verdict             sensei.target_verdict not null
, mode                sensei.target_mode    not null
, reading             numeric
, threshold           numeric
, effective_threshold numeric
, reason_code         text
, fix_items           jsonb                 not null default '[]'
, fix_title           text
, fix_detail          text
, evaluated_at        timestamptz           not null
, pushed_at           timestamptz           not null default now()
, constraint target_results_one_per_head unique nulls not distinct
      (target_id, repository_id, subject_kind, subject_key, head_sha)
);

alter table dojo.target_results enable row level security;

comment on table target_results is
'Pushed target evaluation results (TG4): a result is one person''s reading, so reads use the repository-metric rule (own / maintainer+ / team lead / admin), never a blanket member read.';
