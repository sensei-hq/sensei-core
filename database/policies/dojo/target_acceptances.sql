set search_path to dojo, extensions;

-- TG6 (#116): an acceptance is readable exactly where its result is
-- (the target_results predicate). Writes only through the definer
-- functions, which gate on lead+ themselves.
revoke insert, update, delete on dojo.target_acceptances from authenticated;
grant select on dojo.target_acceptances to authenticated;

drop policy if exists target_acceptances_result_read on dojo.target_acceptances;
create policy target_acceptances_result_read on dojo.target_acceptances
    for select to authenticated
    using (exists (
        select 1 from dojo.target_results r
         where r.id = result_id
           and dojo.can_read_repository_metric(r.repository_id, 'user', r.principal_id, r.tenant_id)));
