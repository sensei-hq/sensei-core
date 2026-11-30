set search_path to dojo, extensions;

create table if not exists dojo.voucher_codes
( code_hash          text        not null
, batch_id           uuid        not null references dojo.voucher_batches(id) on delete cascade
, created_at         timestamptz not null default now()
, redeemed_at        timestamptz
, redeemed_by_tenant uuid        references dojo.tenants(id) on delete set null
, constraint voucher_codes_pkey primary key (code_hash)
);

create index if not exists voucher_codes_batch_idx
    on dojo.voucher_codes(batch_id);

comment on table dojo.voucher_codes
     is 'Issued voucher codes, hashed (#549). Plaintext exists only at mint time (returned once to the operator) — the DB never holds a usable code. Single-use: redeemed_at set by redeem_voucher, never cleared. No session role reads or writes this table, ever.';
comment on column dojo.voucher_codes.code_hash
     is 'md5 hex of the full code. md5, deliberately: the property needed is preimage resistance (unbroken), not collision resistance, and it avoids a pgcrypto dependency the embedded dojo PG lacks.';
