set search_path to dojo, extensions;

create table if not exists dojo.voucher_batches
( id                uuid        not null default gen_random_uuid()
, code_prefix       text        not null
, plan_grant        text        not null
, window_days       integer     not null
, max_redemptions   integer     not null
, partner_tag       text
, created_by        text
, created_at        timestamptz not null default now()
, updated_at        timestamptz not null default now()
, constraint voucher_batches_pkey primary key (id)
, constraint voucher_batches_prefix_check check (code_prefix ~ '^[A-Z0-9-]{2,12}$')
, constraint voucher_batches_window_check check (window_days > 0)
, constraint voucher_batches_max_check check (max_redemptions > 0)
);

comment on table dojo.voucher_batches
     is 'Voucher batches (#549): time-boxed plan grants for evaluation and partners. A batch mints N random codes (see mint_voucher_codes); each redemption grants the plan''s modules for window_days. Metadata is session-readable; the codes themselves live as hashes in voucher_codes. Writes are service_role only (operator tooling).';
comment on column dojo.voucher_batches.code_prefix
     is 'Uppercase prefix every minted code carries (e.g. EVAL, ACME) — routing + human sorting, not secrecy.';
comment on column dojo.voucher_batches.plan_grant
     is 'Plan the redemption grants (must have rows in plan_modules — enforced at redeem, not by FK, so plans stay data).';
comment on column dojo.voucher_batches.partner_tag
     is 'Set for partner batches (reporting); null for general evaluation batches.';
