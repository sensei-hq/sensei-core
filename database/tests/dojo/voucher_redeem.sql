-- Vouchers: time-boxed plan grants for evaluation and partners (#549).
--
-- WHAT BREAKS THIS TEST: the redeem contract changing (unknown/used codes
-- refusing alike, batch caps, admin-only, newest-wins, silent expiry);
-- the active-voucher view drifting from newest-unexpired; any session
-- read of code hashes; any session write to batches/codes/redemptions.
--
-- Run from database/tests/ (psql $DATABASE_URL -f dojo/voucher_redeem.sql,
-- or run.sh). Rolls back.
begin;

-- Fixtures: two users, two tenants; zoe admins T, max contributes to T and
-- admins U (a foreign admin must not redeem for T).
insert into dojo.principals (id, auth_user_id, display_name) values
  ('a0000000-0000-4000-8000-0000000000e1', 'a1000000-0000-4000-8000-0000000000e1', 'zoe'),
  ('a0000000-0000-4000-8000-0000000000e2', 'a1000000-0000-4000-8000-0000000000e2', 'max');

insert into dojo.tenants (id, key, origin, slug, name, dojo_url) values
  ('b0000000-0000-4000-8000-0000000000ea', 'organization/ztest-vou-t', 'organization',
   'ztest-vou-t', 'vouchers fixture T', 'dojo.sensei-hq.org/organization/ztest-vou-t'),
  ('b0000000-0000-4000-8000-0000000000eb', 'organization/ztest-vou-u', 'organization',
   'ztest-vou-u', 'vouchers fixture U', 'dojo.sensei-hq.org/organization/ztest-vou-u');

insert into dojo.memberships (tenant_id, user_id, role, kind, authenticated_via) values
  ('b0000000-0000-4000-8000-0000000000ea', 'a0000000-0000-4000-8000-0000000000e1', 'admin', 'employer', 'github_oauth'),
  ('b0000000-0000-4000-8000-0000000000ea', 'a0000000-0000-4000-8000-0000000000e2', 'contributor', 'employer', 'github_oauth'),
  ('b0000000-0000-4000-8000-0000000000eb', 'a0000000-0000-4000-8000-0000000000e2', 'admin', 'employer', 'github_oauth');

-- Plan grants for the test (the seed file pins the shipped pro set; here
-- two tiny plans distinguish newest-wins).
insert into dojo.plan_modules (plan, module) values
  ('ztest-plan-a', 'metrics-impact'),
  ('ztest-plan-b', 'delivery-trackers');

-- Three batches: EVAL-A (plan-a, 2 redemptions), EVAL-B (plan-b, 2
-- redemptions) and MINI (plan-b, 1 redemption — the cap test).
insert into dojo.voucher_batches (id, code_prefix, plan_grant, window_days, max_redemptions, created_by) values
  ('c0000000-0000-4000-8000-0000000000e1', 'ZTEVA', 'ztest-plan-a', 14, 2, 'voucher test'),
  ('c0000000-0000-4000-8000-0000000000e2', 'ZTEVB', 'ztest-plan-b', 7, 2, 'voucher test'),
  ('c0000000-0000-4000-8000-0000000000e3', 'ZTMINI', 'ztest-plan-b', 7, 1, 'voucher test');

do $$
declare
  v_a1 text;
  v_a2 text;
  v_b1 text;
  v_mini1 text;
  v_mini2 text;
  r_plan text;
  r_expires timestamptz;
  r_modules text[];
  n int;
begin
  -- Minting returns plaintext once; the table holds hashes only.
  select code into v_a1 from dojo.mint_voucher_codes('c0000000-0000-4000-8000-0000000000e1', 1);
  select code into v_a2 from dojo.mint_voucher_codes('c0000000-0000-4000-8000-0000000000e1', 1);
  select code into v_b1 from dojo.mint_voucher_codes('c0000000-0000-4000-8000-0000000000e2', 1);
  select code into v_mini1 from dojo.mint_voucher_codes('c0000000-0000-4000-8000-0000000000e3', 1);
  select code into v_mini2 from dojo.mint_voucher_codes('c0000000-0000-4000-8000-0000000000e3', 1);
  if v_a1 is null or v_a1 = v_a2 then
    raise exception 'minting must return distinct plaintext codes.';
  end if;
  if v_a1 not like 'ZTEVA-%' or v_b1 not like 'ZTEVB-%' or v_mini1 not like 'ZTMINI-%' then
    raise exception 'codes carry their batch prefix, saw %, % and %.', v_a1, v_b1, v_mini1;
  end if;
  select count(*) into n from dojo.voucher_codes
   where code_hash in (v_a1, v_b1, v_mini1);
  if n <> 0 then
    raise exception 'code hashes must never equal plaintext.';
  end if;

  -- Zoe (T admin) redeems: plan, windowed expiry, granted modules.
  perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000e1"}', true);
  select plan, expires_at, modules into r_plan, r_expires, r_modules
    from dojo.redeem_voucher(v_a1, 'b0000000-0000-4000-8000-0000000000ea');
  if r_plan is distinct from 'ztest-plan-a' then
    raise exception 'redeem must return the batch plan, saw %.', r_plan;
  end if;
  if r_modules is distinct from array['metrics-impact'] then
    raise exception 'redeem must return the granted modules, saw %.', r_modules;
  end if;
  if r_expires < now() + interval '13 days' or r_expires > now() + interval '15 days' then
    raise exception 'redeem must expire ~14 days out, saw %.', r_expires;
  end if;
  select count(*) into n from dojo.voucher_redemptions
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  if n <> 1 then
    raise exception 'one redemption row per redeem, saw %.', n;
  end if;

  -- Unknown and used codes refuse ALIKE (no validity oracle).
  begin
    perform dojo.redeem_voucher('ZTEVA-NOSUCHCODE', 'b0000000-0000-4000-8000-0000000000ea');
    raise exception 'an unknown code was accepted.';
  exception when raise_exception then
    if sqlerrm <> 'voucher code invalid or already redeemed' then raise; end if;
  end;
  begin
    perform dojo.redeem_voucher(v_a1, 'b0000000-0000-4000-8000-0000000000ea');
    raise exception 'a used code was accepted twice.';
  exception when raise_exception then
    if sqlerrm <> 'voucher code invalid or already redeemed' then raise; end if;
  end;

  -- The batch cap binds: MINI allows 1 (run as max, the U admin).
  perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000e2"}', true);
  perform dojo.redeem_voucher(v_mini1, 'b0000000-0000-4000-8000-0000000000eb');
  begin
    perform dojo.redeem_voucher(v_mini2, 'b0000000-0000-4000-8000-0000000000eb');
    raise exception 'a redemption past the batch cap was accepted.';
  exception when raise_exception then
    if sqlerrm <> 'voucher batch exhausted' then raise; end if;
  end;

  -- Max is only a contributor on T: refused there.
  begin
    perform dojo.redeem_voucher(v_a2, 'b0000000-0000-4000-8000-0000000000ea');
    raise exception 'a non-admin redeem was accepted.';
  exception when raise_exception then
    if sqlerrm <> 'not a tenant admin' then raise; end if;
  end;

  -- Newest wins: T redeems plan-b after plan-a; the view shows the newer
  -- grant only. (Run as zoe again.)
  perform set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000e1"}', true);
  perform dojo.redeem_voucher(v_b1, 'b0000000-0000-4000-8000-0000000000ea');
  select array_agg(module order by module) into r_modules
    from dojo.active_voucher_modules
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  if r_modules is distinct from array['delivery-trackers'] then
    raise exception 'newest voucher must win, saw %.', r_modules;
  end if;

  -- Expiry falls back to the older live grant (and to nothing past that):
  -- silent, declarative, no sweeper.
  update dojo.voucher_redemptions set expires_at = now() - interval '1 hour'
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea'
     and batch_id = 'c0000000-0000-4000-8000-0000000000e2';
  select array_agg(module order by module) into r_modules
    from dojo.active_voucher_modules
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  if r_modules is distinct from array['metrics-impact'] then
    raise exception 'expiry must fall back to the older live grant, saw %.', r_modules;
  end if;
  update dojo.voucher_redemptions set expires_at = now() - interval '1 hour'
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  select count(*) into n from dojo.active_voucher_modules
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  if n <> 0 then
    raise exception 'past all expiries the tenant must read no voucher grant.';
  end if;
end $$;

-- RLS: batch metadata + plan modules are readable (hashes never are);
-- redemptions read own-tenant only; nothing here is session-writable.
set local role authenticated;
select set_config('request.jwt.claims', '{"sub":"a1000000-0000-4000-8000-0000000000e1"}', true);
do $$
declare
  n int;
begin
  select count(*) into n from dojo.voucher_batches;
  if n < 2 then
    raise exception 'batch metadata must be session-readable, saw %.', n;
  end if;
  select count(*) into n from dojo.plan_modules where plan like 'ztest-plan-%';
  if n <> 2 then
    raise exception 'plan modules must be session-readable, saw %.', n;
  end if;
  select count(*) into n from dojo.voucher_redemptions
   where tenant_id = 'b0000000-0000-4000-8000-0000000000ea';
  if n <> 2 then
    raise exception 'zoe must read her own 2 redemptions, saw %.', n;
  end if;
  select count(*) into n from dojo.voucher_redemptions
   where tenant_id = 'b0000000-0000-4000-8000-0000000000eb';
  if n <> 0 then
    raise exception 'zoe must not read U redemptions, saw %.', n;
  end if;
  begin
    perform 1 from dojo.voucher_codes limit 1;
    raise exception 'code hashes must not be session-readable.';
  exception when insufficient_privilege then null;
  end;
  begin
    insert into dojo.voucher_batches (code_prefix, plan_grant, window_days, max_redemptions)
      values ('ZX', 'ztest-plan-a', 1, 1);
    raise exception 'a session batch insert was allowed.';
  exception when insufficient_privilege then null;
  end;
end $$;
reset role;

rollback;
