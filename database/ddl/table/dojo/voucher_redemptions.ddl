set search_path to dojo, extensions;

create table if not exists dojo.voucher_redemptions
( id          uuid        not null default gen_random_uuid()
, tenant_id   uuid        not null references dojo.tenants(id) on delete cascade
, batch_id    uuid        not null references dojo.voucher_batches(id)
, code_hash   text        not null references dojo.voucher_codes(code_hash)
, redeemed_at timestamptz not null default clock_timestamp()
, expires_at  timestamptz not null
, constraint voucher_redemptions_pkey primary key (id)
);

create index if not exists voucher_redemptions_tenant_idx
    on dojo.voucher_redemptions(tenant_id, redeemed_at desc);
create index if not exists voucher_redemptions_batch_idx
    on dojo.voucher_redemptions(batch_id);

comment on table dojo.voucher_redemptions
     is 'Voucher redemptions (#549): which tenant holds which batch grant until when. Append-only audit — rows are never updated or deleted; expiry and newest-wins are computed by active_voucher_modules, so nothing lingers past its window. Written only by redeem_voucher.';
comment on column dojo.voucher_redemptions.redeemed_at
     is 'Real time (clock_timestamp), not transaction time: newest-wins orders by it, and two redeems in one transaction must not tie.';
