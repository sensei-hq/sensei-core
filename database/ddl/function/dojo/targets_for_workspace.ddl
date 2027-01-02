set search_path to dojo, extensions;

-- Every target row governing a workspace, for the management surface
-- (TG2, sensei-core#96): the tenant's dojo rows, the workspace's own
-- rows (all subject rungs), and its repositories' rows. Gate:
-- can_read_workspace — no read access, no rows. Per row: may_edit via
-- the one role rule; entitled/reason_code via target_entitlement for
-- repository rows (true/null for the rest). Comparator derived from
-- the metric direction, as everywhere.
create or replace function dojo.targets_for_workspace(p_workspace_id uuid)
    returns table (
        target_id uuid, level sensei.target_level, metric_key text, paths text[],
        threshold numeric, comparator text, mode sensei.target_mode, ratchet boolean,
        delta_scoped boolean, min_coverage numeric, entitled boolean, reason_code text,
        may_edit boolean, set_by uuid, set_at timestamptz, note text
    )
    language sql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
    select t.id, t.level, m.key, t.paths, t.threshold,
           case when m.direction = 'higher_better' then '>=' else '<=' end,
           t.mode, t.ratchet, g.delta_scoped, g.min_coverage,
           coalesce(e.entitled, true), e.reason_code,
           dojo.target_may_set(t.tenant_id, t.level, t.workspace_id, t.repository_id),
           t.set_by, t.set_at, t.note
      from dojo.targets t
      join dojo.workspaces w on w.id = p_workspace_id
      join sensei.metrics m on m.id = t.metric_id
      left join sensei.metric_gating g on g.metric_id = t.metric_id
      left join lateral dojo.target_entitlement(t.repository_id) e
             on t.level = 'repository'
     where dojo.can_read_workspace(p_workspace_id)
       and t.tenant_id = w.tenant_id
       and (t.level = 'dojo'
            or (t.workspace_id = p_workspace_id)
            or (t.level = 'repository'
                and exists (select 1 from dojo.repositories_in_workspaces riw
                             where riw.repository_id = t.repository_id
                               and riw.workspace_id = p_workspace_id
                               and riw.tenant_id = w.tenant_id)));
$$;

revoke all on function dojo.targets_for_workspace(uuid) from public;
grant execute on function dojo.targets_for_workspace(uuid) to authenticated;

comment on function dojo.targets_for_workspace(uuid) is
'Management listing for one workspace: dojo + workspace + repository-rung rows with per-row may_edit (the rung role rule) and entitlement for repository rows. No read access → no rows.';
