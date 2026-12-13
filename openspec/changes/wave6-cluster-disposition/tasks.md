# Tasks: wave6-cluster-disposition

Baselines (2026-12-12): Wave 6 section is numbers-only;
leads noted in design.md. No code: the audit IS the work.

## 1. Evidence

- [ ] 1.1 For #147 #148 #174 #192 #229 #272: git history (both
  repos), backlog/burndown text, code-today check. Record
  verdict + evidence per number (commands + commits).

## 2. Write + file

- [ ] 2.1 Rewrite burndown Wave 6 section as the disposition
  table (context line kept; verdicted-elsewhere sentence kept).
- [ ] 2.2 File one precise issue per `still-true` verdict;
  link from the table. Close core #22 citing the table.

## 3. Gates, release

- [ ] 3.1 `make test-fast` green (doc-links over edited docs).
- [ ] 3.2 `make release-core v=patch`; close #22 (rides batch
  with sensei `wave8-epics-disposition`).
