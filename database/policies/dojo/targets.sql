-- RLS for dojo.targets (TG2, sensei-core#96).
--
-- Members read their tenant's targets; there are NO insert/update/delete
-- policies for authenticated — writes go exclusively through the
-- SECURITY DEFINER functions (dojo.target_set / dojo.target_clear),
-- which enforce the per-rung role rule and D80 tighten-only inside the
-- function body. Table privileges are revoked so a direct write fails
-- even before RLS is consulted.
alter table dojo.targets enable row level security;

revoke insert, update, delete on dojo.targets from authenticated;
grant select on dojo.targets to authenticated;

drop policy if exists targets_read_member on dojo.targets;
create policy targets_read_member on dojo.targets
    for select to authenticated
    using (dojo.is_member(tenant_id));
