set search_path to dojo, extensions;

-- Entitlement verdict for ONE repository as the CALLER sees it (TG2,
-- sensei-core#96): reads the caller's own dojo.all_my_repositories row
-- (the WP8 verdict grain) and maps its entitlement_refusal code:
--   null           → entitled
--   unclaimed / not_subscribed / subscription_expired → (false, 'needs_pro')
--   forge_visibility_unknown / _stale                 → (false, 'visibility_unknown')
--   anything else                                     → (false, <raw code>)
--   no row for the caller                             → (false, 'not_found')
-- Used by dojo.target_set (repository level) and dojo.targets_resolve.
create or replace function dojo.target_entitlement(p_repository_id uuid)
    returns table (entitled boolean, reason_code text)
    language sql
    stable
    security invoker
    set search_path = dojo, pg_temp
as $$
    select case
             when r.entitlement_refusal is null then true
             else false
           end as entitled,
           case r.entitlement_refusal
             when null                         then null
             when 'unclaimed'                  then 'needs_pro'
             when 'not_subscribed'             then 'needs_pro'
             when 'subscription_expired'       then 'needs_pro'
             when 'forge_visibility_unknown'   then 'visibility_unknown'
             when 'forge_visibility_stale'     then 'visibility_unknown'
             else r.entitlement_refusal
           end as reason_code
      from dojo.all_my_repositories r
     where r.repository_id = p_repository_id
       and r.principal_id = dojo.current_principal_id()
     union all
     select false, 'not_found'
     where not exists (
        select 1 from dojo.all_my_repositories r
         where r.repository_id = p_repository_id
           and r.principal_id = dojo.current_principal_id());
$$;

revoke all on function dojo.target_entitlement(uuid) from public;
grant execute on function dojo.target_entitlement(uuid) to authenticated;

comment on function dojo.target_entitlement(uuid) is
'Caller-grain entitlement for one repository over dojo.all_my_repositories: (entitled, reason_code) with billing codes mapped to needs_pro and capture codes to visibility_unknown.';
