#!/usr/bin/env python3
"""Test what a change can break, not everything.

The crates a diff touches, every workspace crate that depends on one of them,
and the guards that read the whole tree (they can move on any Rust change):
the indexer's two dangling-reference ratchets and senseid's architecture
guards. A `sensei-model` change, or `--full`, runs the whole workspace.

    scripts/test-affected.py [BASE]      # BASE defaults to origin/develop
    scripts/test-affected.py --full
    scripts/test-affected.py --dry-run   # print the plan, run nothing

A crate that reaches Postgres (it depends on sqlx-postgres) runs with
`--test-threads=1`; the rest run threaded. Every step runs; it exits non-zero
when any failed, listing them.
"""

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
GUARDS = [
    ("sensei-indexer", ["the_references_that_name_no_declaration_are_a_measured_and_split_set",
                        "no_reference_names_a_declaration_that_differs_only_in_its_reach"]),
    ("sensei-engine", ["architecture::"]),
    ("senseid", ["shell_tests::"]),
]
EVERYTHING = {"sensei-model"}


def sh(cmd: list[str], **kw) -> str:
    return subprocess.run(cmd, cwd=ROOT, check=True, capture_output=True, text=True, **kw).stdout


def changed_files(base: str) -> list[str]:
    out = set(sh(["git", "diff", "--name-only", f"{base}...HEAD"]).split())
    out |= set(sh(["git", "diff", "--name-only", "HEAD"]).split())
    out |= set(sh(["git", "ls-files", "--others", "--exclude-standard"]).split())
    return sorted(out)


def workspace() -> tuple[dict[str, pathlib.Path], dict[str, set[str]], set[str]]:
    """Package dirs, each package's workspace dependents, and the DB-backed set."""
    meta = json.loads(sh(["cargo", "metadata", "--format-version", "1"]))
    members = set(meta["workspace_members"])
    pkgs = {p["id"]: p for p in meta["packages"]}
    dirs = {pkgs[i]["name"]: pathlib.Path(pkgs[i]["manifest_path"]).parent for i in members}
    names = {i: pkgs[i]["name"] for i in members}
    deps: dict[str, set[str]] = {n: set() for n in dirs}
    for node in meta["resolve"]["nodes"]:
        if node["id"] not in members:
            continue
        for d in node["deps"]:
            if d["pkg"] in members and any(k["kind"] in (None, "normal") for k in d["dep_kinds"]):
                deps[names[node["id"]]].add(names[d["pkg"]])
    dependents: dict[str, set[str]] = {n: set() for n in dirs}
    for n, ds in deps.items():
        for d in ds:
            dependents[d].add(n)
    # A crate reaches Postgres when it, or a workspace crate under it, uses sqlx-postgres.
    direct_db = {pkgs[i]["name"] for i in members
                 if any(d["name"] == "sqlx-postgres" for d in pkgs[i]["dependencies"])}
    db = set(direct_db)
    for n in dirs:
        stack, seen = [n], set()
        while stack:
            c = stack.pop()
            if c in direct_db:
                db.add(n)
            for d in deps[c] - seen:
                seen.add(d)
                stack.append(d)
    return dirs, dependents, db


def affected(files: list[str], dirs: dict[str, pathlib.Path], dependents: dict[str, set[str]]) -> set[str]:
    hit = set()
    for f in files:
        path = (ROOT / f).resolve()
        owners = [n for n, d in dirs.items() if path.is_relative_to(d)]
        if owners:
            hit.add(max(owners, key=lambda n: len(str(dirs[n]))))
    closure, stack = set(hit), list(hit)
    while stack:
        for d in dependents[stack.pop()] - closure:
            closure.add(d)
            stack.append(d)
    return closure


def test_cmd(pkg: str, db: set[str], filters: list[str] | None = None) -> list[str]:
    cmd = ["cargo", "test", "-p", pkg]
    if pkg == "senseid":
        cmd += ["--bin", "senseid"]
    extra = list(filters or [])
    if pkg in db:
        extra.append("--test-threads=1")
    if filters:
        extra.append("--nocapture")
    return cmd + (["--"] + extra if extra else [])


def main() -> int:
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    full, dry = "--full" in sys.argv, "--dry-run" in sys.argv
    base = args[0] if args else "origin/develop"
    dirs, dependents, db = workspace()
    files = [] if full else changed_files(base)
    rust = full or any(f.endswith((".rs", "Cargo.toml", "Cargo.lock", "build.rs")) or f.startswith("crates/")
                       for f in files)
    pkgs = set(dirs) if full else affected(files, dirs, dependents)
    if pkgs & EVERYTHING:
        full, pkgs = True, set(dirs)

    plan: list[list[str]] = []
    if rust:
        plan.append(["cargo", "fmt", "--all", "--check"])
        plan.append(["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
        if full:
            plan.append(["cargo", "test", "--workspace", "--", "--test-threads=1"])
        else:
            for pkg in sorted(pkgs):
                plan.append(test_cmd(pkg, db))
            for pkg, filters in GUARDS:
                if pkg not in pkgs:
                    plan.append(test_cmd(pkg, db, filters))
    print(f"test-affected: base {base}; {len(files)} changed file(s); "
          f"{'full workspace' if full else ', '.join(sorted(pkgs)) or 'no crate'}")
    if not plan:
        print("test-affected: no Rust changed — nothing to run here (the static gates run in test-fast).")
        return 0
    # Every step runs, so one run reports every failure instead of the first.
    failed = []
    for cmd in plan:
        print("  $ " + " ".join(cmd), flush=True)
        if dry:
            continue
        if subprocess.run(cmd, cwd=ROOT, env=os.environ).returncode != 0:
            failed.append(" ".join(cmd))
            print("test-affected: FAILED — " + " ".join(cmd), file=sys.stderr, flush=True)
    if failed:
        print(f"test-affected: {len(failed)} step(s) failed:", file=sys.stderr)
        for f in failed:
            print("  " + f, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
