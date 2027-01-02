set search_path to sensei, extensions;

-- One evaluated target reading on the daemon (TG4, #114). Ticket and
-- sprint subjects push to the dōjō (shared_at set on acceptance);
-- working-tree change subjects stay local forever.
create table if not exists sensei.target_results (
  id                 uuid                primary key default gen_random_uuid()
, repository_id      uuid                not null references sensei.repositories(id) on delete cascade
, target_id          uuid                not null
, subject_kind       text                not null check (subject_kind in ('change','ticket','sprint'))
, subject_key        text
, head_sha           text                not null
, base_sha           text
, metric_key         text                not null
, paths              text[]
, level              sensei.target_level not null
, mode               sensei.target_mode  not null
, threshold          numeric             not null
, effective_threshold numeric            not null
, comparator         text                not null
, reading            numeric
, baseline           numeric
, coverage           numeric
, verdict            sensei.target_verdict not null
, reason_code        text
, fix_items          jsonb               not null default '[]'
, fix_title          text
, fix_detail         text
, persona_id         uuid
, evaluated_at       timestamptz         not null default now()
, shared_at          timestamptz
, constraint target_results_one_per_head unique nulls not distinct
      (target_id, repository_id, subject_kind, subject_key, head_sha)
);

create index if not exists target_results_unshared_idx
    on sensei.target_results (repository_id, evaluated_at)
    where shared_at is null and subject_kind in ('ticket','sprint');

comment on table sensei.target_results is
'Daemon evaluation results (TG4): one row per (target, repository, subject, head); re-evaluation of the same head replaces it. shared_at is set only when the dōjō accepted the push — ticket/sprint rows only, never a working-tree change.';

comment on column sensei.target_results.target_id
     is 'The dojo.targets row id in the dōjō database (plain uuid — cross-database).';
comment on column sensei.target_results.reason_code
     is 'For not_measured: read_failed | no_reading | thin_coverage | index_incomplete | no_development_branch.';
