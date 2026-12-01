-- RLS for dojo.voucher_batches (#549).
--
-- Batch metadata (prefix, plan, window, cap, partner tag) is readable by
-- every authenticated session — it names no usable code and the
-- active-voucher view joins through it. Writes are service_role only
-- (operator tooling mints batches; sessions redeem through the function,
-- never by writing rows).
alter table dojo.voucher_batches enable row level security;

grant select on dojo.voucher_batches to authenticated;

drop policy if exists voucher_batches_read_all on dojo.voucher_batches;
create policy voucher_batches_read_all on dojo.voucher_batches
    for select to authenticated
    using (true);
