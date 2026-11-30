set search_path to dojo, extensions;

-- The tenant's live voucher grant: the newest unexpired redemption's
-- plan modules (#549). Newest-wins and silent expiry are declarative
-- here — no sweeper, no materialized rows to clean. A tenant with only
-- expired redemptions reads no rows (back to the base plan); with
-- stacked live ones the newest decides. Readers layer these ON states
-- under manual tenant overrides (an explicit ops flip beats a bulk
-- grant) and over the global defaults.
create or replace view dojo.active_voucher_modules as
-- NOTE: new columns go LAST. CREATE OR REPLACE VIEW cannot rename or
-- reorder: a middle insertion fails the deploy with "cannot change name
-- of view column". Readers select by name, so position is free.
select r.tenant_id
     , pm.module
     , r.expires_at as grant_expires_at
     , r.id as redemption_id
     , r.batch_id
     , b.plan_grant as plan
  from dojo.voucher_redemptions r
  join dojo.voucher_batches b on b.id = r.batch_id
  join dojo.plan_modules pm on pm.plan = b.plan_grant
 where r.expires_at > now()
   and r.id = (select r2.id
                 from dojo.voucher_redemptions r2
                where r2.tenant_id = r.tenant_id
                  and r2.expires_at > now()
                order by r2.redeemed_at desc, r2.id desc
                limit 1);

comment on view dojo.active_voucher_modules
     is 'Live voucher grant per tenant (#549): newest unexpired redemption × its plan modules. Session reads flow through the base tables'' RLS (own redemptions, all batches/modules).';
