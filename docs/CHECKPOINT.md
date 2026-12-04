# CHECKPOINT — 2026-12-04: S9 cut — verified end to end, awaiting GitHub approval

**Goal (user):** working sensei-core, sensei and dōjō with relay gone; push; THEN relay
separately. Relay folder (`~/Developer/sensei-hq/relay`) only HOLDS moved code; its `docs/`
is the user's — untouched.

**User rulings today:** core public, FSL-1.1-ALv2 (licensor "Sensei HQ"); keep history from
the original start date, employer-domain emails removed; Pavan's commits → his GitHub
noreply (id 204984704); private `sensei-hq/sensei-core` renamed to `sensei-monorepo` (the
archive); `.env.dev` dropped (untracked); `feature/windows-distribution` merged (done,
b17460d1c; Windows README section carried into the sensei template).

**Done (lane step8-indexer, committed, NOT pushed):** templates + workflows; Cargo.lock
settled from monorepo pins; public core (https pin, no deploy key, Rust cache);
`scripts/split/history.py` (ownership = export's `belongs()`, mailmap, redact file,
private-names denylist outside digests); live leaks scrubbed (employer name ×4 files,
Pavan's home path in the flake).

**Verified** (`scratchpad/verify-all.sh 10`): histories core 3,473 / sensei 4,226 / dōjō 765
commits from 2026-03-06; cut tree == export byte for byte; hook audit clean ×3; history
scan: no private names / foreign identities; gitleaks: fixtures only; tests core 4,537/0,
sensei 985/0 (locked).

**Next (ASK first):** rename sensei-core → sensei-monorepo; `git remote set-url` the
monorepo FIRST; create sensei-core (private), push hist + cut, tag core-v0.28.2; export
sensei against the published tag, cut, force-push to sensei-hq/sensei, delete its stray
branch; create private sensei-hq/dojo, push → user reviews → flip public (ASK) → CI.

**Open:** core has no hosted workflow yet; tags not carried; Pavan should check the
flake's dbd input (now github:sensei-hq/dbd).
