-- RLS for dojo.plan_modules (#549).
--
-- The plan catalogue is public to every session (which modules a plan
-- unlocks is product information, and the voucher view joins through
-- it). Writes are service_role only — product scope, like the toggle
-- registry.
alter table dojo.plan_modules enable row level security;

grant select on dojo.plan_modules to authenticated;

drop policy if exists plan_modules_read_all on dojo.plan_modules;
create policy plan_modules_read_all on dojo.plan_modules
    for select to authenticated
    using (true);
