#!/usr/bin/env python3
"""Every '# pinned:' scenario reference resolves to a test that executes.

The PRD scenario corpus (docs/prd/modules/**/*.feature) pins behaviour to
tests with `# pinned: <name>` comments. Nothing verified the name still
exists — a renamed test silently rotted the pin while the scenario kept
claiming coverage (sensei-core#81).

  python3 scripts/check-pins.py            check the tree
  python3 scripts/check-pins.py --test     self-check on a temporary tree

Rules:
- A pin naming a Rust test in this repo passes only if the test exists and
  is not #[ignore]d (an ignored test is a vacuous pin — #82 owns those).
- A pin naming a TypeScript test in the sibling sensei checkout passes if
  it resolves there. Without the sibling checkout (core-only CI), TS pins
  pass only via the allowlist.
- scripts/pins-allowlist.tsv (<pin><TAB><reason>) carries pins that pass
  for a stated reason. The list can only shrink: a row whose Rust pin now
  resolves to an executing test here fails stale, as does a row naming a
  pin no scenario uses. A pin may also name a SQL-suite test file
  (database/tests/**/*.sql, by path or basename). A row may NOT
excuse a vacuous (#[ignore]d) pin
  (#82): fixture-seed the test or downgrade the scenario to a gap.

Exit 1 with `file:line: pin '<name>' — <problem>` per failure.
"""
import os
import re
import sys
import tempfile

sys.dont_write_bytecode = True
PIN = re.compile(r"#\s*pinned:\s*(.+?)\s*$")
RUST_FN = re.compile(r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)")
TS_TEST = re.compile(r"""\b(?:it|test)(?:\.\w+)?\(\s*(['"`])((?:(?!\1).){2,}?)\1""")
ALLOW = os.path.join("scripts", "pins-allowlist.tsv")


def scenario_pins(root):
    out = []
    base = os.path.join(root, "docs", "prd", "modules")
    for dirpath, _dirs, files in os.walk(base):
        for f in sorted(files):
            if not f.endswith(".feature"):
                continue
            p = os.path.join(dirpath, f)
            with open(p, encoding="utf-8", errors="ignore") as fh:
                for i, line in enumerate(fh, 1):
                    m = PIN.search(line)
                    if m:
                        out.append((os.path.relpath(p, root), i, m.group(1)))
    return out


def rust_tests(root):
    """name -> ignored? for every #[test] fn under <root>/crates/."""
    tests = {}
    if not root or not os.path.isdir(root):
        return None
    base = os.path.join(root, "crates")
    for dirpath, _dirs, files in os.walk(base):
        for f in sorted(files):
            if not f.endswith(".rs"):
                continue
            pending_test = pending_ignore = False
            with open(os.path.join(dirpath, f), encoding="utf-8", errors="ignore") as fh:
                for line in fh:
                    s = line.strip()
                    if s.startswith("#["):
                        if "ignore" in s.split("]")[0]:
                            pending_ignore = True
                        if re.search(r"#\[(tokio::)?test\b", s):
                            pending_test = True
                        continue
                    m = RUST_FN.match(s)
                    if m:
                        if pending_test:
                            tests[m.group(1)] = pending_ignore
                        pending_test = pending_ignore = False
                    elif s:
                        pending_test = pending_ignore = False
    return tests


def ts_tests(sensei_root):
    """Test titles from the sibling sensei checkout, or None if absent."""
    if not sensei_root or not os.path.isdir(sensei_root):
        return None
    names = set()
    for sub in ("app/src", "app/e2e", "packages"):
        base = os.path.join(sensei_root, sub)
        if not os.path.isdir(base):
            continue
        for dirpath, _dirs, files in os.walk(base):
            if "node_modules" in dirpath:
                continue
            for f in files:
                if not re.search(r"\.(spec|test)(\.|$)", f):
                    continue
                with open(os.path.join(dirpath, f), encoding="utf-8", errors="ignore") as fh:
                    for m in TS_TEST.finditer(fh.read()):
                        names.add(m.group(2))
    return names


def sql_tests(root):
    """SQL-suite test files under database/tests/: both the repo-relative
    path ('database/tests/dojo/x.sql') and the bare basename resolve."""
    names = set()
    base = os.path.join(root, "database", "tests")
    if not os.path.isdir(base):
        return names
    for dirpath, _dirs, files in os.walk(base):
        for f in files:
            if f.endswith(".sql"):
                names.add(f)
                names.add(os.path.relpath(os.path.join(dirpath, f), root).replace(os.sep, "/"))
    return names


def load_allowlist(root):
    path = os.path.join(root, ALLOW)
    rows = {}
    if os.path.exists(path):
        with open(path, encoding="utf-8") as fh:
            for line in fh:
                line = line.rstrip("\n")
                if not line or line.startswith("#"):
                    continue
                name, _, reason = line.partition("\t")
                rows[name] = reason or "(no reason)"
    return rows


def check(root, sensei_root):
    pins = scenario_pins(root)
    rust = rust_tests(root) or {}
    rust_sib = rust_tests(sensei_root)  # None when no sibling checkout
    ts = ts_tests(sensei_root)
    sql = sql_tests(root)
    allow = load_allowlist(root)
    used = set()
    failures = []

    def executing_elsewhere(name):
        if name in rust and not rust[name]:
            return True
        if rust_sib is not None and name in rust_sib and not rust_sib[name]:
            return True
        return (ts is not None and name in ts) or name in sql

    for rel, lineno, name in pins:
        used.add(name)
        where = f"{rel}:{lineno}: pin '{name}'"
        ignored = (name in rust and rust[name]) or (
            rust_sib is not None and name in rust_sib and rust_sib[name])
        if executing_elsewhere(name):
            if name in allow and name in rust:
                failures.append(
                    f"{where} — stale allowlist row: test now executes; "
                    f"remove the row from {ALLOW}")
            continue
        if ignored:
            if name not in allow:
                failures.append(
                    f"{where} — test is #[ignore]d (vacuous pin; "
                    f"fixture-seed it or downgrade the scenario, #82)")
            continue
        if name in allow:
            continue  # cross-repo pin, or known-ignored handled above
        if rust_sib is None and ts is None:
            failures.append(
                f"{where} — no test by that name here and no sensei "
                f"checkout to resolve a cross-repo pin against; fix the "
                f"pin or allowlist it in {ALLOW}")
        else:
            failures.append(
                f"{where} — no test by that name in this repo or the "
                f"sensei checkout; fix the pin or downgrade the scenario")
    for name in sorted(set(allow) - used):
        failures.append(f"{ALLOW}: stale row '{name}' — no scenario pins it; remove the row")
    for name, reason in allow.items():
        if "#[ignore]" in reason:
            failures.append(
                f"{ALLOW}: row '{name}' excuses a vacuous pin — fixture-seed the "
                f"test or downgrade the scenario (#82); vacuous pins are not allowlistable")
    return failures, len(pins), len(allow)


def self_test():
    failures = []

    def expect(cond, label):
        if not cond:
            failures.append(label)

    with tempfile.TemporaryDirectory() as td:
        core = os.path.join(td, "core")
        sensei = os.path.join(td, "sensei")
        scen = os.path.join(core, "docs/prd/modules/m/scenarios")
        os.makedirs(scen)
        os.makedirs(os.path.join(core, "crates/x"))
        os.makedirs(os.path.join(core, "scripts"))
        with open(os.path.join(scen, "a.feature"), "w") as fh:
            fh.write(
                "Feature: t\n"
                "  # pinned: good_test\n  Scenario: good\n"
                "  # pinned: missing_test\n  Scenario: missing\n"
                "  # pinned: ignored_test\n  Scenario: ignored\n"
                "  # pinned: ts title here\n  Scenario: ts\n"
                "  # pinned: cross_repo_test\n  Scenario: cross\n"
                "  # pinned: sibling_rust_test\n  Scenario: sibling rust\n"
                "  # pinned: database/tests/dojo/sample.sql\n  Scenario: sql\n")
        with open(os.path.join(core, "crates/x/lib.rs"), "w") as fh:
            fh.write(
                "#[test]\nfn good_test() {}\n"
                "#[test]\n#[ignore]\nfn ignored_test() {}\n"
                "fn helper() {}\n")
        os.makedirs(os.path.join(core, "database", "tests", "dojo"))
        with open(os.path.join(core, "database", "tests", "dojo", "sample.sql"), "w") as fh:
            fh.write("-- sql suite test\n")
        spec_dir = os.path.join(sensei, "app/src")
        os.makedirs(spec_dir)
        with open(os.path.join(spec_dir, "x.spec.ts"), "w") as fh:
            fh.write("it('ts title here', () => {})\n")
        sib_crate = os.path.join(sensei, "crates/s")
        os.makedirs(sib_crate)
        with open(os.path.join(sib_crate, "lib.rs"), "w") as fh:
            fh.write("#[test]\nfn sibling_rust_test() {}\n")

        got, total, _n = check(core, sensei)
        expect(total == 7, f"self-test: expected 7 pins, saw {total}")
        joined = "\n".join(got)
        expect("missing_test" in joined, "self-test: missing pin not reported")
        expect("ignored_test" in joined, "self-test: ignored pin not reported")
        expect("cross_repo_test" in joined, "self-test: cross pin not reported without allowlist")
        expect("good_test" not in joined, "self-test: good pin falsely reported")
        expect("ts title here" not in joined, "self-test: TS pin falsely reported")
        expect("sibling_rust_test" not in joined, "self-test: sibling Rust pin falsely reported")

        with open(os.path.join(core, ALLOW), "w") as fh:
            fh.write("ignored_test\tseeded under #82\ncross_repo_test\tlives in sensei\n")
        got, _t, _n = check(core, sensei)
        joined = "\n".join(got)
        expect("ignored_test" not in joined, "self-test: allowlisted ignored pin still reported")
        expect("cross_repo_test" not in joined, "self-test: allowlisted cross pin still reported")
        expect("missing_test" in joined, "self-test: missing pin lost after allowlist")

        # TS pin must also pass with no sensei checkout when allowlisted,
        # and fail without the row.
        got, _t, _n = check(core, None)
        joined = "\n".join(got)
        expect("ts title here" in joined, "self-test: TS pin unresolved without checkout not reported")
        expect("sibling_rust_test" in joined, "self-test: sibling Rust pin unresolved without checkout not reported")
        with open(os.path.join(core, ALLOW), "a") as fh:
            fh.write("ts title here\tno checkout in core CI\nstale_row\tunused\n")
        got, _t, _n = check(core, None)
        joined = "\n".join(got)
        expect("ts title here" not in joined, "self-test: allowlisted TS pin still reported")
        expect("stale_row" in joined, "self-test: stale allowlist row not reported")

        # #82: a row excusing a vacuous pin is refused outright.
        with open(os.path.join(core, ALLOW), "a") as fh:
            fh.write("good_test\t#[ignore]d test — burn down somewhere\n")
        got, _t, _n = check(core, None)
        joined = "\n".join(got)
        expect(
            "good_test" in joined and "vacuous" in joined,
            "self-test: #[ignore] allowlist row not refused (#82)",
        )

    if failures:
        for f in failures:
            print(f"self-test FAIL: {f}")
        return 1
    print("check-pins self-test ok")
    return 0


def main():
    if "--test" in sys.argv:
        return self_test()
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    sensei = os.environ.get("SENSEI") or os.path.join(root, "..", "sensei")
    failures, total, allowed = check(root, sensei)
    if failures:
        for f in failures:
            print(f)
        print(f"check-pins: {len(failures)} failure(s) across {total} pins")
        return 1
    print(f"check-pins: {total} pins resolve ({allowed} allowlisted), 0 failures")
    return 0


if __name__ == "__main__":
    sys.exit(main())
