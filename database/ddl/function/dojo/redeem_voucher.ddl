set search_path to dojo, extensions;

-- Redeem a voucher code for a tenant (#549). Atomic: validates the code,
-- enforces the batch cap (row-locked, race-safe), records the redemption
-- and marks the code used — all or nothing. Unknown and used codes
-- refuse ALIKE (no validity oracle). Admin-only per tenant (the route
-- gates too; the function does not trust it). Returns the granted plan,
-- its expiry, and the granted modules.
create or replace function dojo.redeem_voucher(p_code text, p_tenant_id uuid)
returns table (plan text, expires_at timestamptz, modules text[])
language plpgsql
volatile
security definer
set search_path = dojo, pg_temp
as $$
declare
  v_hash text := md5(p_code);
  v_batch_id uuid;
  v_used boolean;
  v_plan text;
  v_window integer;
  v_cap integer;
  v_count integer;
  v_expires timestamptz;
begin
  if not dojo.tenant_role_at_least(p_tenant_id, 'admin') then
    raise exception 'not a tenant admin';
  end if;
  select batch_id, redeemed_at is not null into v_batch_id, v_used
    from dojo.voucher_codes where code_hash = v_hash;
  if not found or v_used then
    raise exception 'voucher code invalid or already redeemed';
  end if;
  select plan_grant, window_days, max_redemptions
    into v_plan, v_window, v_cap
    from dojo.voucher_batches where id = v_batch_id for update;
  select count(*) into v_count
    from dojo.voucher_redemptions where batch_id = v_batch_id;
  if v_count >= v_cap then
    raise exception 'voucher batch exhausted';
  end if;
  -- Aliased: the OUT param `plan` would otherwise collide with the
  -- column (`column reference "plan" is ambiguous`).
  select count(*) into v_count
    from dojo.plan_modules pm where pm.plan = v_plan;
  if v_count = 0 then
    raise exception 'voucher plan grants nothing';
  end if;
  v_expires := now() + make_interval(days => v_window);
  insert into dojo.voucher_redemptions (tenant_id, batch_id, code_hash, expires_at)
    values (p_tenant_id, v_batch_id, v_hash, v_expires);
  update dojo.voucher_codes
     set redeemed_at = now(), redeemed_by_tenant = p_tenant_id
   where code_hash = v_hash;
  plan := v_plan;
  expires_at := v_expires;
  -- No coalesce: an empty grant raised above, so array_agg cannot return
  -- null here — and a mask for it would lie (D83).
  select array_agg(pm.module order by pm.module)
    into modules from dojo.plan_modules pm where pm.plan = v_plan;
  return next;
end;
$$;

comment on function dojo.redeem_voucher(text, uuid) is
'Redeem a voucher code for a tenant (#549). Atomic + race-safe; unknown/used codes refuse alike; tenant-admin only. service_role and authenticated may execute (the function enforces the rest).';

revoke all on function dojo.redeem_voucher(text, uuid) from public, anon;
grant execute on function dojo.redeem_voucher(text, uuid) to authenticated, service_role;
