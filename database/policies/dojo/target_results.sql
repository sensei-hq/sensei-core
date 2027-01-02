set search_path to dojo, extensions;

-- TG4 (#114): a result is one person's reading — the repository-metric
-- rule applies unchanged (own, maintainer+, team lead, admin). Writes
-- only through the definer dojo.target_results_file, which validates
-- the whole batch before filing any of it.
revoke insert, update, delete on dojo.target_results from authenticated;
grant select on dojo.target_results to authenticated;

drop policy if exists target_results_member_read on dojo.target_results;
create policy target_results_member_read on dojo.target_results
    for select to authenticated
    using (dojo.can_read_repository_metric(repository_id, 'user', principal_id, tenant_id));
