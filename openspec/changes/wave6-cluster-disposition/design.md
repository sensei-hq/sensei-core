# Design: wave6-cluster-disposition

## Method (same order for every number)

1. Burndown + retriage text: `08-issue-burndown.md` waves,
   `docs/backlog.md` (both repos), the shipped list.
2. Git history both repos: subject/body grep for the number
   (`#147`, `(#147)`, bare `147` in feat/fix lines), then read
   the candidate commits — subject match alone is not evidence
   the NUMBER's work landed; the commit must cover the
   re-described defect.
3. Code today: does the defect/gap still exist? (The
   `still-true` test is present-tense code, not vibes.)
4. Verdict + evidence line. Empty searches are recorded
   verbatim (commands run, zero hits) — that record is what
   makes `undescribable` auditable rather than lazy.

## Leads already in hand (re-verify, don't trust)

- #147: `d35f6f2d feat(graph): abstractions view...` mentions
  it. Wave 6 is "indexer quality cluster" feeding Wave 7
  confidence chain — #147 may be a metrics/quality item since
  shipped inside a larger feat.
- #148: `40620c7b fix(mcp): the graph knew the callers; the
  query looked in the wrong column`.
- #174: `a691c47d feat(indexer): Self names the enclosing
  type; the residue is decomposed and is NOT actionable`.
- #229: `1afcc08b feat(indexer): git history as repository
  facts (#224)` — tagged #224, may carry #229 inside.
- #192, #272: no number hits yet — the dig.

## Output shape

Burndown Wave 6 section becomes a table:
`| # | What it was | Verdict | Evidence |`
One row per number. `still-true` rows link the new issue.
The section keeps its one-line context (feeds Wave 7) above
the table. `#146/#152/#246/#258` stay as the existing
verdicted-elsewhere sentence (unchanged).

## Gates

Docs-only: `make test-fast` (doc-links + fabrication guards
run over the edited burndown). No code, no version-bearing
behaviour change — but the batch still cuts the patch per
batch discipline (docs state is shipped state).
