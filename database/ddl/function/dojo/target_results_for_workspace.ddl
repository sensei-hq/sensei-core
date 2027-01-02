set search_path to dojo, extensions;

-- Results for one workspace since a date (TG4, #114): detail rows the
-- caller may read under the repository-metric rule, PLUS per
-- (repository, metric, day) aggregates for anyone who can read the
-- workspace — aggregates withhold groups of fewer than 2 contributors
-- (F4/D68 floor, implemented here; workspace_metric_series does not
-- state it on develop yet). A caller who can neither read the
-- workspace nor view it gets nothing.
create or replace function dojo.target_results_for_workspace(
    p_workspace_id uuid,
    p_since        date
)
    returns table (
        repository_id uuid, metric_key text, day date, principal_id uuid,
        subject_kind text, subject_key text, head_sha text,
        verdict sensei.target_verdict, mode sensei.target_mode,
        reading numeric, threshold numeric, effective_threshold numeric,
        reason_code text, fix_items jsonb, fix_title text, fix_detail text,
        evaluated_at timestamptz,
        met_count bigint, missed_count bigint, not_measured_count bigint,
        contributors bigint
    )
    language sql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
    with repos as (
        select riw.repository_id, riw.tenant_id
          from dojo.repositories_in_workspaces riw
         where riw.workspace_id = p_workspace_id
    ), gated as (
        select * from repos
         where dojo.can_read_workspace(p_workspace_id)
            or dojo.is_workspace_viewer(p_workspace_id)
    )
    -- Detail rows the caller may read (own / maintainer / lead / admin).
    select r.repository_id, m.key, r.evaluated_at::date, r.principal_id,
           r.subject_kind, r.subject_key, r.head_sha,
           r.verdict, r.mode, r.reading, r.threshold, r.effective_threshold,
           r.reason_code, r.fix_items, r.fix_title, r.fix_detail, r.evaluated_at,
           null, null, null, null
      from dojo.target_results r
      join gated g on g.repository_id = r.repository_id
      join dojo.targets t on t.id = r.target_id
      join sensei.metrics m on m.id = t.metric_id
     where r.evaluated_at::date >= p_since
       and dojo.can_read_repository_metric(r.repository_id, 'user', r.principal_id, r.tenant_id)
    union all
    -- Aggregates (≥2 contributors), never a principal.
    select r.repository_id, m.key, r.evaluated_at::date, null,
           null, null, null,
           null, null, null, null, null,
           null, null, null, null, null,
           count(*) filter (where r.verdict = 'met'),
           count(*) filter (where r.verdict = 'missed'),
           count(*) filter (where r.verdict = 'not_measured'),
           count(distinct r.principal_id)
      from dojo.target_results r
      join gated g on g.repository_id = r.repository_id
      join dojo.targets t on t.id = r.target_id
      join sensei.metrics m on m.id = t.metric_id
     where r.evaluated_at::date >= p_since
     group by r.repository_id, m.key, r.evaluated_at::date
    having count(distinct r.principal_id) >= 2;
$$;

revoke all on function dojo.target_results_for_workspace(uuid, date) from public;
grant execute on function dojo.target_results_for_workspace(uuid, date) to authenticated;

comment on function dojo.target_results_for_workspace(uuid, date) is
'Workspace results since a date (TG4): readable detail rows plus per-(repository, metric, day) aggregates withheld below 2 contributors. No read access → no rows.';
