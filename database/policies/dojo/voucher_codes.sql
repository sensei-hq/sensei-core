-- RLS for dojo.voucher_codes (#549).
--
-- Fully closed to sessions: no grant, no policy. A hash read is a code
-- oracle (minting is 48-bit, but enumeration must not even start), so
-- only service_role — which bypasses RLS — touches this table, through
-- mint_voucher_codes and redeem_voucher.
alter table dojo.voucher_codes enable row level security;
