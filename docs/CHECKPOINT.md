# CHECKPOINT — toggles lane, slice 2 done + develop merged

Slice: release toggles (#549), slice 2 of 3. Branch `lane/release-toggles`.
Done: app/dojo nav gating, v1 manifest + seed, local override UX,
push-down persistence; merged origin/develop (code-read slice).
Remain: post-merge full-suite green → push lane → slice 3 (billing+vouchers).

Next command: `git push origin lane/release-toggles` once the running
`cargo test -p senseid` (post-merge) reports green; then start slice 3.

Open questions: none. Release signing key (CI secret +
`SENSEI_RELEASE_PUBKEY`) still designed-not-wired; CI itself is down on
billing (jobs never start) — local gates are the signal.

Known-broken: none. Full suites green pre-merge (senseid 5327, app
4130, dojo 2573, SQL 107, template stamped, clippy, fmt, fabrication).
Merge resolutions verified at touched-area level (ratchet 1200/233,
`use_checkout`+`/api/code-scope` mapped); full suite re-running.
