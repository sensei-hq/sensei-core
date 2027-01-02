set search_path to dojo, extensions;

-- Record the fate of an acceptance's follow-up draft (TG6, #116):
-- 'filed' (the lead filed it by hand) or 'written' (a workspace
-- writer created it once writeback exists). Lead+ of the tenant.
create or replace function dojo.target_follow_up_record(
    p_result_id uuid,
    p_state     text,
    p_key       text
)
    returns dojo.target_acceptances
    language plpgsql
    volatile
    security definer
    set search_path = dojo, pg_temp
as $$
#variable_conflict use_column
declare
    v_tenant uuid;
    updated  dojo.target_acceptances%rowtype;
begin
    if p_state not in ('filed', 'written') then
        raise exception 'follow-up state must be filed or written, got %', p_state
            using errcode = 'invalid_parameter_value';
    end if;
    select a.tenant_id into v_tenant
      from dojo.target_acceptances a where a.result_id = p_result_id;
    if not found then
        raise exception 'no acceptance for result %', p_result_id using errcode = 'no_data_found';
    end if;
    if not dojo.tenant_role_at_least(v_tenant, 'lead') then
        raise exception 'recording a follow-up takes a lead of the dōjō'
            using errcode = 'insufficient_privilege';
    end if;
    update dojo.target_acceptances a
       set follow_up_state = p_state,
           follow_up_key   = p_key
     where a.result_id = p_result_id
    returning a.* into updated;
    return updated;
end;
$$;

revoke all on function dojo.target_follow_up_record(uuid, text, text) from public;
grant execute on function dojo.target_follow_up_record(uuid, text, text) to authenticated;

comment on function dojo.target_follow_up_record(uuid, text, text) is
'Record a follow-up draft as filed (by hand) or written (by a workspace writer); lead+ only.';
