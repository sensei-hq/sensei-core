#!/usr/bin/env python3
"""How often the hosts still name relay — a ratchet that only goes down.

Relay leaves as an add-on (docs/spec/relay/2026-12-03-relay-as-its-own-repo.md):
nothing in sensei, the core or the dōjō may name it. Until the cut, the files bound
for the relay repository (RELAY_BOUND) sit in this tree beside the hosts. This
counts the production lines OUTSIDE them that say "relay" (comments and tests left
out), per language, against the ceilings in relay-ratchet.toml. A count above its
ceiling fails: a host started naming relay again. A count below fails too, until
the ceiling is lowered to it, so the ratchet keeps what a slice won.

Second, the add-on's own store reads the host only through published views (spec
E4): its SQL names its own schemas (relay, relay_archive) and `published`, never a
host table. That count must be 0.

    scripts/split/relay_ratchet.py            # check
    scripts/split/relay_ratchet.py --files    # also list each counted file
"""

from __future__ import annotations

import fnmatch
import pathlib
import re
import subprocess
import sys
import tomllib
from collections import Counter

ROOT = pathlib.Path(__file__).resolve().parents[2]
CEILINGS = ROOT / "scripts/split/relay-ratchet.toml"

# The add-on's own files: they leave whole, so they may name relay (spec §1.1, §2 (a)).
RELAY_BOUND = [
    "crates/relay/**", "crates/dojo-protocol/src/relay_inbox.rs",
    "crates/engine/src/relay_drivers/**", "crates/engine/src/dojo/relay_*.rs",
    "crates/senseid/src/api/handlers/relay.rs", "crates/senseid/src/store_tests/relay_*",
    "crates/dojo-protocol/src/relay.rs",
    "app/src/**/relay*", "app/src/**/relay*/**", "app/e2e/**/relay*",
    "packages/state/relay/**",
    "dojo/src/**/relay*", "dojo/src/**/relay*/**",
    "database/ddl/*/relay/**", "database/ddl/*/relay_archive/**", "database/ddl/*/dojo/relay_*",
    "database/policies/relay/**", "database/policies/relay_archive/**", "database/policies/dojo/relay_*",
    "database/tests/relay/**", "database/tests/dojo/relay_*", "database/apply/*/relay_*",
    "marketplace/plugins/*/hooks/gate*",
    "scripts/relay-*", "scripts/check-no-now-relay.py",
]
LANGUAGES = {
    "rust": (".rs", "Cargo.toml"),
    "ts": (".ts", ".js", ".svelte"),
    "db": (".ddl", ".sql", ".yaml", ".jsonl", ".dbml"),
}
HOSTS = ("crates/", "app/", "packages/", "dojo/", "database/")
# The add-on's local store: the SQL that will run in relayd against sensei's database.
RELAY_STORE: tuple[str, ...] = ()
HOST_TABLE = re.compile(r"\b(?:sensei|activity|inference|staging)\.[a-z_]+")
WORD = re.compile(r"relay", re.IGNORECASE)


# A bound module still has to be REGISTERED in its host: the `pub mod` line
# in the crate root and its architecture-layer row name the bound module.
# Those two registration lines are the seam, not the host starting to name
# relay — everything else in those files still counts.
REGISTRATION_LINES = (
    re.compile(r"^\s*pub mod relay_drivers;\s*$"),
    re.compile(r"^\s*pub mod relay_inbox;\s*$"),
    re.compile(r'^\s*\("relay_drivers", Layer::'),
)


def bound(path: str) -> bool:
    return any(fnmatch.fnmatch(path, g) for g in RELAY_BOUND)


def language(path: str) -> str | None:
    for lang, suffixes in LANGUAGES.items():
        if path.endswith(suffixes):
            return lang
    return None


def is_test(path: str) -> bool:
    name = path.rsplit("/", 1)[-1]
    return (
        "/tests/" in path or "/e2e/" in path or "/store_tests/" in path or "/test-stubs/" in path
        or name.endswith(("_tests.rs", "test_support.rs", ".harness.svelte"))
        or ".spec." in name or ".test." in name
        or path.startswith("database/tests/")
    )


def production(path: str, text: str) -> str:
    """The text with comments and, for Rust, the trailing `#[cfg(test)]` module removed."""
    if path.endswith(".rs"):
        cut = re.search(r"^#\[cfg\(test\)\]\s*\n(?:#\[[^\n]*\]\s*\n)*\s*(?:pub(?:\([a-z]+\))?\s+)?mod\s", text, re.M)
        if cut:
            text = text[: cut.start()]
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        return re.sub(r"//[^\n]*", "", text)
    if path.endswith((".ts", ".js", ".svelte")):
        text = re.sub(r"/\*.*?\*/|<!--.*?-->", "", text, flags=re.S)
        return re.sub(r"(^|[^:])//[^\n]*", r"\1", text)
    if path.endswith((".ddl", ".sql")):
        return re.sub(r"--[^\n]*", "", text)
    if path.endswith(".yaml") or path.endswith("Cargo.toml"):
        return re.sub(r"#[^\n]*", "", text)
    return text


def measure() -> tuple[Counter, dict[str, Counter]]:
    files = subprocess.run(["git", "ls-files"], cwd=ROOT, check=True, capture_output=True,
                           text=True).stdout.split("\n")
    totals: Counter = Counter()
    per_file: dict[str, Counter] = {lang: Counter() for lang in LANGUAGES}
    for f in files:
        if not f.startswith(HOSTS) or bound(f) or is_test(f):
            continue
        lang = language(f)
        if lang is None:
            continue
        try:
            text = production(f, (ROOT / f).read_text())
        except UnicodeDecodeError:
            continue
        n = sum(
            1
            for line in text.split("\n")
            if WORD.search(line) and not any(rx.search(line) for rx in REGISTRATION_LINES)
        )
        if n:
            totals[lang] += n
            per_file[lang][f] = n
    return totals, per_file


def host_reads() -> list[str]:
    """Each line of the add-on's store that names a host table, as `file:line`."""
    if not RELAY_STORE:
        return []  # the add-on's store has left this repository
    files = subprocess.run(["git", "ls-files", *RELAY_STORE], cwd=ROOT, check=True,
                           capture_output=True, text=True).stdout.split()
    found = []
    for f in files:
        if is_test(f):
            continue
        text = production(f, (ROOT / f).read_text())
        for i, line in enumerate(text.split("\n"), 1):
            if HOST_TABLE.search(line):
                found.append(f"{f}:{i}: {line.strip()[:90]}")
    return found


def main() -> int:
    ceilings = tomllib.loads(CEILINGS.read_text())["ceiling"]
    totals, per_file = measure()
    reads = host_reads()
    if reads:
        print(f"relay-ratchet: the add-on's store reads {len(reads)} host table line(s); it may read "
              f"only its own schemas and `published` views (spec E4):", file=sys.stderr)
        for r in reads:
            print("    " + r, file=sys.stderr)
    if "--files" in sys.argv:
        for lang, counts in per_file.items():
            for f, n in counts.most_common():
                print(f"{lang:5} {n:4}  {f}")
    failed = False
    for lang in LANGUAGES:
        got, cap = totals[lang], ceilings[lang]
        if got > cap:
            print(f"relay-ratchet: {lang}: {got} host lines name relay, above the ceiling {cap} — "
                  f"a host started naming relay (run with --files)", file=sys.stderr)
            failed = True
        elif got < cap:
            print(f"relay-ratchet: {lang}: {got} host lines name relay, below the ceiling {cap} — "
                  f"lower it to {got} in scripts/split/relay-ratchet.toml", file=sys.stderr)
            failed = True
        else:
            print(f"relay-ratchet: {lang}: {got} host lines name relay (ceiling {cap}).")
    return 1 if failed or reads else 0


if __name__ == "__main__":
    sys.exit(main())
