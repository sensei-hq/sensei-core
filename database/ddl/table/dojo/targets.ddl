set search_path to dojo, extensions;

create table if not exists dojo.targets (
  id             uuid               primary key default gen_random_uuid()
, tenant_id      uuid               not null references dojo.tenants(id) on delete cascade
, level          sensei.target_level not null
, workspace_id   uuid               references dojo.workspaces(id) on delete cascade
, repository_id  uuid               references dojo.repositories(id) on delete cascade
, subject_key    text
, subject_label  text
, metric_id      uuid               not null references sensei.metrics(id)
, paths          text[]
, threshold      numeric            not null
, mode           sensei.target_mode not null
, ratchet        boolean            not null default false
, set_by         uuid               not null references dojo.principals(id)
, set_at         timestamptz        not null default now()
, note           text
, loosens        boolean            not null default false
, constraint targets_level_shape check (
        (level = 'dojo'       and workspace_id is null     and repository_id is null     and subject_key is null)
     or (level = 'workspace'  and workspace_id is not null and repository_id is null     and subject_key is null)
     or (level = 'repository' and workspace_id is null     and repository_id is not null and subject_key is null)
     or (level in ('sprint','task_type','task')
                              and workspace_id is not null and repository_id is null     and subject_key is not null))
, constraint targets_one_per_rung unique nulls not distinct
        (tenant_id, level, workspace_id, repository_id, subject_key, metric_id, paths)
);

create index if not exists targets_tenant_metric_idx
    on dojo.targets (tenant_id, metric_id);

comment on table dojo.targets is
'Targets (TG2, sensei-core#96): a metric threshold setter at a rung of the ladder, resolved strictest-wins across rungs. The comparator (>= or <=) is NOT stored — it derives from the metric catalogue direction at read time, so a direction change re-aims every target without a migration. Writes go through dojo.target_set (definer); RLS is select-for-members only.';

comment on column dojo.targets.level
     is 'The rung that set this target (sensei.target_level order = specificity). No team rung exists (D13).';
comment on column dojo.targets.workspace_id
     is 'Set for workspace/repository/sprint/task_type/task levels per targets_level_shape; NULL at dojo/repository levels.';
comment on column dojo.targets.repository_id
     is 'Set only at repository level.';
comment on column dojo.targets.subject_key
     is 'Sprint external_id | issue type | ticket key, per level (Q4); NULL at dojo/workspace/repository levels.';
comment on column dojo.targets.subject_label
     is 'Display label for the subject (a sprint name); never matched on.';
comment on column dojo.targets.metric_id
     is 'The guarded metric (sensei.metrics). Eligibility (metric_gating.eligible) is enforced at target_set.';
comment on column dojo.targets.paths
     is 'Guarded-path globs (e.g. {auth/**}); NULL = the whole repository. Distinct paths resolve independently.';
comment on column dojo.targets.threshold
     is 'The numeric bar. Compared under the metric direction comparator (not stored).';
comment on column dojo.targets.mode
     is 'Consequence: block > warn > off (resolution takes the strongest applicable).';
comment on column dojo.targets.ratchet
     is 'True: the effective bar also tracks the workspace baseline (never stricter than the target, never looser than own history).';
comment on column dojo.targets.set_by
     is 'Principal who set the target (current_principal_id() at write time).';
comment on column dojo.targets.set_at
     is 'When the target was set or last updated.';
comment on column dojo.targets.note
     is 'Setter''s note, shown beside the target.';
comment on column dojo.targets.loosens
     is 'D80: true only when this row looses a wider rung value and the setter held the wider rung''s role (target_set step 2b).';
