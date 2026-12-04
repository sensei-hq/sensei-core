#!/usr/bin/env python3
"""Check the monorepo against its split (scripts/split/repos.toml).

1. Every tracked file has exactly one owner: a repository, a shared copy, or a
   file the export generates. A file with none would be lost by the split.
2. Every relative path a code or config file names (`../packages/x`, a Cargo
   `path = "../engine"`) resolves into its own repository, a shared or generated
   file, or a repository its own `depends_on` lists. Anything else is an edge the
   split would cut, or a cycle between repositories.

    scripts/split/check.py            # report; non-zero on any finding
    scripts/split/check.py --edges    # also print the cross-repository edges
    scripts/split/check.py --strings  # also follow quoted root-relative paths (a review aid)
"""

from __future__ import annotations

import pathlib
import posixpath
import re
import subprocess
import sys
import tomllib
from collections import Counter, defaultdict

ROOT = pathlib.Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "scripts/split/repos.toml"
# Prose and data name paths without depending on them; a doc link is checked by
# check-doc-links, per repository, after the split.
SKIP_SUFFIXES = (".md", ".tsv", ".lock", ".svg", ".png", ".jpg", ".pyc", ".jsonl", ".snap")
RELATIVE = re.compile(r"(?<![\w/.])((?:\.\./)+[\w@.\-]+(?:/[\w@.\-\[\]()]+)*)")
# `concat!(env!("CARGO_MANIFEST_DIR"), "/../../database")`: relative to the crate, not the file.
MANIFEST_RELATIVE = re.compile(r"CARGO_MANIFEST_DIR[^;]*?\"/?((?:\.\./)+[\w@.\-]+(?:/[\w@.\-]+)*)")
# A path joined onto the repository root (`workspace_root().join("some/file")`).
ROOT_JOIN = re.compile(r"\b(?:workspace_root|repo_root)\(\)[^;]*?\.join\(\"([\w@.\-]+(?:/[\w@.\-]+)*)\"\)")
# `let root = workspace_root();` then `root.join("…")` — only in a file that binds `root` so;
# elsewhere `root` is a temporary directory a test builds.
ROOT_VAR_JOIN = re.compile(r"\broot\.join\(\"([\w@.\-]+(?:/[\w@.\-]+)*)\"\)")
ROOT_VAR_BOUND = re.compile(r"let root = (?:workspace_root|repo_root)\(\)")
# A quoted path from the repository root (`'dojo/src'`, `"database/ddl/..."`).
ROOT_RELATIVE = re.compile(r"[\"'`]((?:[\w.\-]+/)+[\w.\-]*)[\"'`]")


def load() -> tuple[dict, dict[str, tuple[str, object]]]:
    m = tomllib.loads(MANIFEST.read_text())
    owners: dict[str, tuple[str, object]] = {}

    def claim(path: str, kind: str, who: object) -> None:
        if path in owners:
            sys.exit(f"split/check: {path} is listed twice ({owners[path]} and {(kind, who)})")
        owners[path] = (kind, who)

    for name, repo in m["repos"].items():
        for p in repo["paths"]:
            claim(p, "repo", name)
    for p, repos in m.get("shared", {}).items():
        claim(p, "shared", repos)
    for p in m.get("generated", {}).get("paths", []):
        claim(p, "generated", None)
    return m, owners


def owner_of(path: str, owners: dict) -> tuple[str, str, object] | None:
    best = None
    for key, val in owners.items():
        if path == key or path.startswith(key + "/"):
            if best is None or len(key) > len(best[0]):
                best = (key, *val)
    return best


def main() -> int:
    edges_flag = "--edges" in sys.argv
    # Quoted root-relative paths are mostly fixtures describing made-up repositories, so
    # they are a report to read, not a gate.
    strings_flag = "--strings" in sys.argv
    manifest, owners = load()
    files = subprocess.run(["git", "ls-files"], cwd=ROOT, check=True, capture_output=True,
                           text=True).stdout.split("\n")
    files = [f for f in files if f]
    tracked = set(files)
    dirs = {posixpath.dirname(f) for f in files}
    while "" in dirs:
        dirs.discard("")
    for f in list(dirs):
        while f:
            f = posixpath.dirname(f)
            if f:
                dirs.add(f)

    findings: list[str] = []
    unowned = [f for f in files if owner_of(f, owners) is None]
    for f in unowned:
        findings.append(f"no owner: {f}")
    stale = [k for k in owners if k not in tracked and k not in dirs]
    for k in stale:
        findings.append(f"listed but not tracked: {k}")

    deps = {n: set(r.get("depends_on", [])) for n, r in manifest["repos"].items()}
    crates = sorted((f for f in files if f.endswith("Cargo.toml")), key=len, reverse=True)
    top_level = {f.split("/")[0] for f in files if "/" in f}
    edges: Counter = Counter()
    bad: dict[tuple[str, str], list[str]] = defaultdict(list)
    for f in files:
        own = owner_of(f, owners)
        if own is None or own[1] != "repo" or f.endswith(SKIP_SUFFIXES):
            continue
        src_repo = own[2]
        try:
            text = (ROOT / f).read_text()
        except (UnicodeDecodeError, IsADirectoryError):
            continue
        binds_root = bool(ROOT_VAR_BOUND.search(text))
        crate = next((posixpath.dirname(c) for c in crates if f.startswith(posixpath.dirname(c) + "/")), None)
        for lineno, line in enumerate(text.split("\n"), 1):
            found = [posixpath.join(posixpath.dirname(f), m.group(1)) for m in RELATIVE.finditer(line)]
            if crate:
                found += [posixpath.join(crate, m.group(1)) for m in MANIFEST_RELATIVE.finditer(line)]
            found += [m.group(1) for m in ROOT_JOIN.finditer(line)]
            if binds_root:
                found += [m.group(1) for m in ROOT_VAR_JOIN.finditer(line)]
            if strings_flag:
                found += [m.group(1) for m in ROOT_RELATIVE.finditer(line)
                          if m.group(1).split("/")[0] in top_level]
            for raw in found:
                target = posixpath.normpath(raw)
                if target.startswith(".."):
                    continue  # outside the repository: a sibling checkout (the website, gateway)
                # Trim to the longest prefix that exists in the tree.
                probe = target
                while probe and probe not in tracked and probe not in dirs:
                    probe = posixpath.dirname(probe)
                if not probe:
                    continue
                t = owner_of(probe, owners)
                if t is None or t[1] != "repo":
                    continue
                dst_repo = t[2]
                if dst_repo == src_repo:
                    continue
                edges[(src_repo, dst_repo)] += 1
                if dst_repo not in deps[src_repo]:
                    bad[(src_repo, dst_repo)].append(f"{f}:{lineno} -> {probe}")

    transition = manifest.get("transition", {})
    for (a, b), where in sorted(bad.items()):
        cap = transition.get(f"{a} -> {b}")
        if cap is not None and len(where) == cap:
            print(f"split/check: {a} -> {b}: {cap} reference(s) left to remove before the cut.")
            continue
        if cap is not None and len(where) < cap:
            findings.append(f"{a} -> {b}: {len(where)} reference(s), below the transition ceiling {cap} — "
                            f"lower it in scripts/split/repos.toml")
            continue
        findings.append(f"{a} -> {b} is not an allowed dependency ({len(where)} reference(s)):")
        findings.extend(f"    {w}" for w in where)
    for edge, cap in transition.items():
        a, _, b = edge.partition(" -> ")
        if cap and (a, b) not in bad:
            findings.append(f"{edge}: 0 reference(s) left — set its transition ceiling to 0")
    if edges_flag:
        for (a, b), n in sorted(edges.items()):
            print(f"edge {a} -> {b}: {n}")
    for line in findings:
        print("split/check: " + line, file=sys.stderr)
    if findings:
        return 1
    print(f"split/check: {len(files)} tracked files, each with one owner; every cross-repository "
          f"reference follows depends_on.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
