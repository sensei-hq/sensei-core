set search_path to dojo, extensions;

-- Resolve the effective targets for one repository context (TG3,
-- sensei-core#96): candidates are the tenant's dojo rows, the rows of
-- the repository's workspace, the repository's own rows, and the
-- workspace's sprint/task_type/task rows matching the context keys.
-- Per (metric, paths): strictest threshold under the metric-direction
-- comparator + strongest mode wins (D80); a loosens=true row replaces
-- every wider row; off wins only through loosens. Ineligible metrics
-- (metric_gating) are dropped. SECURITY DEFINER because target rows
-- are read across rungs the caller may not directly select; the gate
-- is can_read_repository — no access, no rows.
create or replace function dojo.targets_resolve(
    p_repository_id uuid,
    p_sprint_key    text,
    p_task_type     text,
    p_task_key      text
)
    returns table (
        target_id uuid, level sensei.target_level, metric_key text, paths text[],
        threshold numeric, comparator text, mode sensei.target_mode, ratchet boolean,
        delta_scoped boolean, min_coverage numeric, unit text, source_label text,
        set_at timestamptz, note text, entitled boolean, reason_code text
    )
    language sql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
    with ctx as (
        select r.tenant_id,
               (select riw.workspace_id
                  from dojo.repositories_in_workspaces riw
                 where riw.repository_id = r.id and riw.tenant_id = r.tenant_id) as workspace_id,
               r.repo_key
          from dojo.repositories r
         where r.id = p_repository_id
    ), candidates as (
        select t.id, t.level, t.workspace_id, t.repository_id, t.subject_key, t.subject_label,
               t.metric_id, t.paths, t.threshold, t.mode, t.ratchet, t.loosens, t.set_at, t.note,
               case t.level
                 when 'dojo'       then 0
                 when 'workspace'  then 1
                 when 'repository' then 2
                 when 'sprint'     then 3
                 when 'task_type'  then 4
                 else 5
               end as specificity,
               m.key as metric_key, m.direction, m.unit,
               g.delta_scoped, g.min_coverage
          from dojo.targets t
          join ctx c on t.tenant_id = c.tenant_id
          join sensei.metrics m on m.id = t.metric_id and m.direction <> 'neutral'
          join sensei.metric_gating g on g.metric_id = t.metric_id and g.eligible
         where (t.level = 'dojo')
            or (t.level = 'workspace'  and t.workspace_id = c.workspace_id)
            or (t.level = 'repository' and t.repository_id = p_repository_id)
            or (t.level = 'sprint'     and t.workspace_id = c.workspace_id and t.subject_key = p_sprint_key)
            or (t.level = 'task_type'  and t.workspace_id = c.workspace_id and lower(t.subject_key) = lower(p_task_type))
            or (t.level = 'task'       and t.workspace_id = c.workspace_id and t.subject_key = p_task_key)
    ), considered as (
        select *,
               max(case when loosens then specificity end) over (
                   partition by metric_id, paths) as loosens_floor
          from candidates
    ), grouped as (
        -- Effective bar = strictest threshold AND strongest mode among
        -- considered rows (the same semantics as the daemon's pure
        -- resolver); the source row below only supplies identity/label.
        select *,
               max(threshold) over (partition by metric_id, paths) as strict_hi,
               min(threshold) over (partition by metric_id, paths) as strict_lo,
               max(case mode when 'block' then 2 when 'warn' then 1 else 0 end) over (
                   partition by metric_id, paths) as strict_mode_rank
          from considered
         where loosens_floor is null or loosens or specificity > loosens_floor
    ), ranked as (
        select *,
               row_number() over (
                   partition by metric_id, paths
                   order by (case when direction = 'higher_better' then -threshold else threshold end),
                            specificity desc
               ) as rn
          from grouped
    )
    select w.id, w.level, w.metric_key, w.paths,
           case when w.direction = 'higher_better' then w.strict_hi else w.strict_lo end,
           case when w.direction = 'higher_better' then '>=' else '<=' end,
           (case w.strict_mode_rank when 2 then 'block' when 1 then 'warn' else 'off' end)::sensei.target_mode,
           w.ratchet, w.delta_scoped, w.min_coverage, w.unit,
           case w.level
             when 'dojo'       then 'Dojo'
             when 'workspace'  then 'Workspace ' || coalesce((select ws.name from dojo.workspaces ws where ws.id = w.workspace_id), '?')
             when 'repository' then 'Repository ' || coalesce((select rp.repo_key from dojo.repositories rp where rp.id = w.repository_id), '?')
             when 'sprint'     then 'Sprint ' || coalesce(w.subject_label, w.subject_key, '?')
             when 'task_type'  then 'Task type ' || coalesce(w.subject_key, '?')
             else 'Task ' || coalesce(w.subject_key, '?')
           end,
           w.set_at, w.note, e.entitled, e.reason_code
      from ranked w
      cross join ctx c
      cross join lateral dojo.target_entitlement(p_repository_id) e
     where w.rn = 1
       and dojo.can_read_repository(p_repository_id, c.tenant_id);
$$;

revoke all on function dojo.targets_resolve(uuid, text, text, text) from public;
grant execute on function dojo.targets_resolve(uuid, text, text, text) to authenticated;

comment on function dojo.targets_resolve(uuid, text, text, text) is
'Effective targets for one repository context (TG3): strictest-wins per (metric, paths) across the six rungs, loosens replaces wider, off only via loosens; comparator derived from metric direction; entitlement via target_entitlement. No read access → no rows.';
