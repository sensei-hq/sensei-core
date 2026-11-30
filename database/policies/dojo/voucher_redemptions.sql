-- RLS for dojo.voucher_redemptions (#549).
--
-- A tenant's members read their own redemptions (the billing screen shows
-- the live grant and its expiry); other tenants' rows are invisible.
-- Writes go through redeem_voucher only — sessions never insert here
-- (the function is the atomic unit: cap + mark + record).
alter table dojo.voucher_redemptions enable row level security;

grant select on dojo.voucher_redemptions to authenticated;

drop policy if exists voucher_redemptions_read_own on dojo.voucher_redemptions;
create policy voucher_redemptions_read_own on dojo.voucher_redemptions
    for select to authenticated
    using (dojo.tenant_role_at_least(tenant_id, 'contributor'));
