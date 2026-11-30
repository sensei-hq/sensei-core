set search_path to dojo, extensions;

-- Mint voucher codes for a batch (#549). Operator tooling (service_role
-- only): returns the plaintext codes ONCE — the table keeps hashes, so
-- an unrecorded code is unrecoverable by design. Retries on the (rare)
-- hash collision until `p_count` codes exist.
create or replace function dojo.mint_voucher_codes(p_batch_id uuid, p_count integer)
returns table (code text)
language plpgsql
volatile
security definer
set search_path = dojo, pg_temp
as $$
declare
  v_prefix text;
  v_code text;
  v_made integer := 0;
begin
  if p_count < 1 or p_count > 1000 then
    raise exception 'mint count must be 1..1000';
  end if;
  select code_prefix into v_prefix
    from dojo.voucher_batches where id = p_batch_id;
  if not found then
    raise exception 'unknown voucher batch';
  end if;
  while v_made < p_count loop
    v_code := v_prefix || '-' || upper(substr(md5(gen_random_uuid()::text), 1, 12));
    insert into dojo.voucher_codes (code_hash, batch_id)
      values (md5(v_code), p_batch_id)
      on conflict (code_hash) do nothing;
    if found then
      v_made := v_made + 1;
      code := v_code;
      return next;
    end if;
  end loop;
end;
$$;

comment on function dojo.mint_voucher_codes(uuid, integer) is
'Mint N voucher codes for a batch (#549). Plaintext returned once; hashes stored. service_role only.';

revoke all on function dojo.mint_voucher_codes(uuid, integer) from public, anon, authenticated;
grant execute on function dojo.mint_voucher_codes(uuid, integer) to service_role;
