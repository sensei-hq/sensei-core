set search_path to dojo, extensions;

-- The ONE role rule for setting targets (TG2, sensei-core#96; D54/D58),
-- shared by dojo.target_set, dojo.target_clear and the may_edit column of
-- dojo.targets_for_workspace:
--   dojo                       → tenant admin
--   workspace                  → administers the workspace
--   repository                 → maintainer of that repository
--   sprint / task_type / task  → maintainer of ANY repository in the
--                                workspace (a lead who is not a maintainer
--                                anywhere in it is refused, D58)
create or replace function dojo.target_may_set(
    p_tenant_id     uuid,
    p_level         sensei.target_level,
    p_workspace_id  uuid,
    p_repository_id uuid
)
    returns boolean
    language sql
    stable
    security definer
    set search_path = dojo, pg_temp
as $$
    select case p_level
        when 'dojo'       then dojo.tenant_role_at_least(p_tenant_id, 'admin')
        when 'workspace'  then dojo.administers_workspace(p_workspace_id)
        when 'repository' then dojo.repo_role_at_least(p_repository_id, 'maintainer')
        else exists (
            select 1
              from dojo.repositories_in_workspaces r
             where r.workspace_id = p_workspace_id
               and dojo.repo_role_at_least(r.repository_id, 'maintainer'))
    end;
$$;

revoke all on function dojo.target_may_set(uuid, sensei.target_level, uuid, uuid) from public;
grant execute on function dojo.target_may_set(uuid, sensei.target_level, uuid, uuid) to authenticated;

comment on function dojo.target_may_set(uuid, sensei.target_level, uuid, uuid) is
'The one role rule for setting a target at a rung (D54/D58): dojo=tenant admin, workspace=workspace admin, repository=repo maintainer, sprint/task_type/task=maintainer of any repo in the workspace.';
