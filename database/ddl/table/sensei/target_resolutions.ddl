set search_path to sensei, extensions;

create table if not exists sensei.target_resolutions (
  repository_id uuid               not null references sensei.repositories(id) on delete cascade
, sprint_key    text
, task_type     text
, task_key      text
, target_id     uuid               not null
, level         sensei.target_level not null
, metric_key    text               not null
, paths         text[]
, threshold     numeric            not null
, comparator    text               not null
, mode          sensei.target_mode not null
, ratchet       boolean            not null default false
, delta_scoped  boolean            not null default false
, min_coverage  numeric
, unit          text
, source_label  text
, set_at        timestamptz
, note          text
, entitled      boolean            not null default false
, reason_code   text
, fetched_at    timestamptz        not null default now()
, constraint target_resolutions_context_metric unique nulls not distinct
      (repository_id, sprint_key, task_type, task_key, metric_key, paths)
);

create index if not exists target_resolutions_repo_idx
    on sensei.target_resolutions (repository_id, fetched_at desc);

comment on table sensei.target_resolutions is
'Daemon replica of resolved targets (TG3, sensei-core#113): the dōjō resolver answer for one repository context, replaced whole per fetch in one transaction. A failed fetch leaves previous rows and fetched_at in place — consumers always show fetched_at and never treat an old replica as current.';

comment on column sensei.target_resolutions.target_id
     is 'The dojo.targets row id in the dōjō database (plain uuid — cross-database, no FK).';
comment on column sensei.target_resolutions.fetched_at
     is 'When this context was last successfully fetched. Stale is visible, never silently fresh.';
