# Proposal: wave6-cluster-disposition

## Why

Core #22: Wave 6 of the burndown (`docs/roadmap/08-issue-burndown.md:335`)
lists #147, #148, #174, #192, #229, #272 by number only. Their
descriptions did not survive the split and no counterpart exists
in either new repo. An undescribed number cannot be worked,
verified, or honestly closed.

## What Changes

For each of the six numbers, an evidence-backed disposition:

1. **Re-describe from git history** — commit subjects/bodies,
   the burndown-retriage audit (`docs/backlog.md` shipped list),
   and code state today reconstruct what the number meant.
2. **Verdict**, one per number:
   - `shipped` — landed, with commit + release evidence;
   - `superseded` — replaced by named later work, with pointer;
   - `still-true` — the defect/gap is verifiably present today:
     file ONE precise new issue (title, repro/evidence, scope)
     and point the table at it;
   - `undescribable` — no evidence survives anywhere: drop it
     here, with the search recorded so the drop is auditable.
3. The Wave 6 section of the burndown is rewritten from
   numbers-only to the disposition table. Core #22 closes when
   all six carry verdicts.

No code changes unless a `still-true` verdict is a trivially
bounded fix found during the audit — then it is still filed,
not fixed inline (one concern per batch; the filing is the
deliverable).

## Non-goals

- No re-litigation of #146/#152/#246/#258 (verdicted elsewhere;
  #246 shipped, #258 is core #20).
- No bulk archaeology beyond the six numbers (git log + both
  repos' docs/issues only; no external trackers).

## Acceptance

- Every number #147 #148 #174 #192 #229 #272 has a verdict with
  cited evidence (commit hash, issue number, or recorded
  empty search).
- Burndown Wave 6 section carries the table; `make test-fast`
  doc-links check green.
- Core #22 closed; any replacement issues filed precisely.
