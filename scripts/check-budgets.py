#!/usr/bin/env python3
"""Enforce indexing perf budgets (benchmarks/budgets.tsv) against a
criterion run's estimates.

Reads each bench's `target/criterion/<bench>/new/estimates.json`
(mean point estimate, ns) and fails when a bench measures over its
budget — or is missing entirely (a bench that stopped running is a
regression in the harness, not a pass).

Usage: python3 scripts/check-budgets.py [criterion_dir]
Default criterion_dir: target/criterion (workspace root).
Exit 0 = every budget held. Exit 1 = breach or missing data.
"""

import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
BUDGETS = ROOT / "benchmarks" / "budgets.tsv"


def budgets() -> list[tuple[str, int]]:
    out = []
    for line in BUDGETS.read_text().splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        name, budget_ns, _note = line.split("\t", 2)
        out.append((name, int(budget_ns)))
    return out


def main() -> int:
    crit = pathlib.Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target" / "criterion"
    failures = []
    for name, budget_ns in budgets():
        est = crit / name / "new" / "estimates.json"
        if not est.exists():
            failures.append(f"{name}: NO MEASUREMENT ({est} missing) — bench did not run")
            continue
        measured = json.loads(est.read_text())["mean"]["point_estimate"]
        status = "ok " if measured <= budget_ns else "OVER"
        print(f"{status} {name}: {measured:.0f}ns measured, {budget_ns}ns budget")
        if measured > budget_ns:
            failures.append(
                f"{name}: {measured:.0f}ns over {budget_ns}ns budget"
            )
    if failures:
        print("\nperf budgets BREACHED:")
        for f in failures:
            print(f"  {f}")
        return 1
    print("\nall perf budgets held")
    return 0


if __name__ == "__main__":
    sys.exit(main())
