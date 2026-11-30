-- RLS for dojo.feature_toggles + tenant_feature_toggles (#549).
--
-- Every authenticated session reads both (nav gating needs them); only the
-- tenant's own override rows are visible. All writes go through service_role
-- (admin tooling / push-down issuance) — product scope is never session-writable.
alter table dojo.feature_toggles enable row level security;
alter table dojo.tenant_feature_toggles enable row level security;

grant select on dojo.feature_toggles to authenticated;
grant select on dojo.tenant_feature_toggles to authenticated;

drop policy if exists feature_toggles_read_all on dojo.feature_toggles;
create policy feature_toggles_read_all on dojo.feature_toggles
    for select to authenticated
    using (true);

drop policy if exists tenant_feature_toggles_read_own on dojo.tenant_feature_toggles;
create policy tenant_feature_toggles_read_own on dojo.tenant_feature_toggles
    for select to authenticated
    using (dojo.tenant_role_at_least(tenant_id, 'contributor'));
