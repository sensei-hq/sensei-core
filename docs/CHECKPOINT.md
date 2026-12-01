# CHECKPOINT — develop: toggles (#549) landed 2026-11-30

Slice: release toggles + vouchers, all 3 slices, merged lane → develop.
Done: toggle registry + signed manifest + daemon/MCP enforcement; dojo
push-down + app/dojo nav gating + local override UX; voucher batches/
redeem/billing access read + daemon upgrade hint + evaluation status.
Verify: senseid 5359, app 4130, dojo 2599, SQL 109, template, clippy,
fmt, fabrication all green. Follow-ups: redeem form UI; release-key
provisioning (CI secret + SENSEI_RELEASE_PUBKEY); CI down on billing.

Also in flight (index-fixes lane): queue-backlog fixes installed +
verified; #584 needs the user's decision; branch_switch None-swallow
(scan.rs:720); overlay phases 3–5, #548, #550; release 0.28.3.

Next command: decide #584 (scheduler bands), or start overlay phase 3.

Known-broken: none.
