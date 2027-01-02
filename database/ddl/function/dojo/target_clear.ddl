set search_path to dojo, extensions;

-- Clear (delete) a target (TG2, sensei-core#96). The same role rule as
-- setting (dojo.target_may_set for the row's rung/scope). An unknown id,
-- or one in a tenant the caller is not a member of, is no_data_found —
-- indistinguishable, so existence never leaks across tenants.
create or replace function dojo.target_clear(p_target_id uuid)
    returns boolean
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
declare
    r dojo.targets%rowtype;
begin
    select * into r from dojo.targets t where t.id = p_target_id;
    if not found or not dojo.is_member(r.tenant_id) then
        raise exception 'target % not found', p_target_id using errcode = 'no_data_found';
    end if;
    if not dojo.target_may_set(r.tenant_id, r.level, r.workspace_id, r.repository_id) then
        raise exception 'you may not clear a % target here', r.level
            using errcode = 'insufficient_privilege';
    end if;
    delete from dojo.targets t where t.id = p_target_id;
    return true;
end;
$$;

revoke all on function dojo.target_clear(uuid) from public;
grant execute on function dojo.target_clear(uuid) to authenticated;

comment on function dojo.target_clear(uuid) is
'Delete a target under the same rung role rule as target_set; unknown or cross-tenant ids are no_data_found.';
