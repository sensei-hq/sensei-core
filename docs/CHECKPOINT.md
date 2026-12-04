# CHECKPOINT — 2026-12-04: S9 cut — core goes PUBLIC (FSL-1.1-ALv2), histories rebuilt

**Goal (user):** working sensei-core, sensei and dōjō with relay gone; push; THEN relay
separately. Relay folder (`~/Developer/sensei-hq/relay`) only HOLDS moved code; its `docs/`
is the user's — untouched.

**User rulings today:** core public under FSL-1.1-ALv2 (licensor "Sensei HQ"); keep each
repo's history from its original start date, employer-domain emails removed; Pavan's
commits → his GitHub noreply (id 204984704). The private `sensei-hq/sensei-core` stays as
the untouched monorepo ARCHIVE (old step 3 "cut commit" dropped).

**Done (lane step8-indexer, committed, NOT pushed):**
- Steps 1–2 (templates, workflows) + export settles each Cargo.lock from the monorepo's pins.
- Public core: https pin, FSL LICENSE, no deploy key / core-access action, Rust cache back;
  fetch-core.sh clones the URL Cargo.toml names.
- `scripts/split/history.py REPO DEST --mailmap F --redact F [--names]`: filter-repo on
  export's `belongs()` rule; mailmap; redaction expressions; private-names denylist redacted
  outside digests. Self-tests in `make check-split`. Out-of-repo inputs:
  `~/.sensei/split.mailmap`, `~/.sensei/split.redact`, `~/.sensei/private-names`.

**Dry runs** (scratchpad): export split7 — core 4,520/0, sensei 979/0 (locked);
history hist1 → gitleaks: no real secret (all fixtures / supabase-demo / GitHub example);
hist2 (names redacted) rescan running.

**Next:** hist2 scan clean → cut commit (export tree) on each history → review file
lists with user → create new public sensei-core (needs: rename the private one to an
archive name — ASK) / push sensei (delete stray branch — ASK) / create private dojo →
flip public (ASK) → CI.

**Open:** `.env.dev`, `.sensei/`, `openspec/`, `docs/` go with the PUBLIC core — user to
review (`.env.dev` not readable by me). Core has no hosted workflow yet. Tags not carried.
